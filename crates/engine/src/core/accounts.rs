//! The Claude login of this machine: reads its status and drives the user's own `claude auth login`.
//! Never keeps or returns tokens.

use std::collections::{BTreeMap, HashMap};
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use regex::Regex;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot, watch};
use url::Url;

use crate::api::{
    Account, AccountError, AccountErrorCode, AccountInfo, AccountResult, AccountStatus, Accounts,
    LoginOutcome, LoginStart,
};
use crate::config::{AgentKind, Config};
use crate::time;

pub const SELF: &str = "self";

const URL_HOSTS: [&str; 3] = ["claude.com", "claude.ai", "anthropic.com"];
const OUTPUT_CAP: usize = 32_768;
const KILL_AFTER: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub struct AccountsOptions {
    /// Added to the environment `claude` gets.
    pub env: BTreeMap<String, String>,
    pub url_timeout: Duration,
    pub login_ttl: Duration,
    pub code_timeout: Duration,
    pub status_timeout: Duration,
    pub expiring_within: Duration,
}

impl Default for AccountsOptions {
    fn default() -> Self {
        Self {
            env: BTreeMap::new(),
            url_timeout: Duration::from_secs(15),
            login_ttl: Duration::from_secs(600),
            code_timeout: Duration::from_secs(45),
            status_timeout: Duration::from_secs(10),
            expiring_within: Duration::from_secs(3 * 86_400),
        }
    }
}

struct Login {
    id: String,
    /// Taken by the one code submission.
    stdin: Option<ChildStdin>,
    submitting: bool,
    kill: Option<oneshot::Sender<()>>,
    /// `Some(code)` once the process is gone.
    exited: watch::Receiver<Option<Option<i32>>>,
}

impl Login {
    fn end(mut self) {
        if let Some(kill) = self.kill.take() {
            // The process may be gone already.
            let _ = kill.send(());
        }
    }
}

type Logins = Arc<Mutex<HashMap<String, Login>>>;

fn locked(logins: &Logins) -> MutexGuard<'_, HashMap<String, Login>> {
    logins.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct AccountsService {
    accounts: Vec<Account>,
    logins: Logins,
    options: AccountsOptions,
}

fn derive_accounts(config: &Config) -> Vec<Account> {
    let mut account: Option<Account> = None;
    for agent in &config.agents {
        let AgentKind::Claude { executable, .. } = &agent.kind else {
            continue;
        };
        account
            .get_or_insert_with(|| Account {
                id: SELF.into(),
                executable: executable.clone().unwrap_or_else(|| "claude".into()),
                agents: Vec::new(),
                host: None,
            })
            .agents
            .push(agent.id.clone());
    }
    account.into_iter().collect()
}

pub fn parse_authorize_url(output: &str) -> Option<String> {
    find_url(output, true)
}

/// `finished`: no more output is coming, so a URL at the very end is complete.
fn find_url(output: &str, finished: bool) -> Option<String> {
    static ANSI: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)").ok()
    });
    static HTTPS: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r#"https://[^\s"'<>\\\x1b\x07]+"#).ok());
    let clean = ANSI.as_ref()?.replace_all(output, "");
    HTTPS
        .as_ref()?
        .find_iter(&clean)
        .filter(|m| finished || m.end() < clean.len())
        .find_map(|m| {
            let url = Url::parse(m.as_str()).ok()?;
            let host = url.host_str()?.to_ascii_lowercase();
            URL_HOSTS
                .iter()
                .any(|h| host == *h || host.ends_with(&format!(".{h}")))
                .then(|| url.to_string())
        })
}

fn code_shape(code: &str) -> bool {
    (1..=2048).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._~#:+/=-".contains(&b))
}

fn error(code: AccountErrorCode, message: &str) -> AccountError {
    AccountError {
        code,
        message: message.into(),
    }
}

async fn forward(mut pipe: impl AsyncRead + Unpin, to: mpsc::Sender<Vec<u8>>) {
    let mut chunk = [0; 4096];
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            // Once nobody listens the pipe is still drained, so the program never blocks on it.
            Ok(n) => {
                let _ = to.send(chunk[..n].to_vec()).await;
            }
        }
    }
}

async fn terminate(child: &mut Child) {
    if let Some(pid) = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(rustix::process::Pid::from_raw)
    {
        // Fails only when it is gone already.
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
    }
    if tokio::time::timeout(KILL_AFTER, child.wait())
        .await
        .is_err()
    {
        let _ = child.kill().await;
    }
}

/// A started login: its id, its output and, once it ends, its exit code.
type Spawned = (
    String,
    mpsc::Receiver<Vec<u8>>,
    watch::Receiver<Option<Option<i32>>>,
);

impl AccountsService {
    pub fn new(config: &Config) -> Self {
        Self::with_options(config, AccountsOptions::default())
    }

    pub fn with_options(config: &Config, options: AccountsOptions) -> Self {
        Self {
            accounts: derive_accounts(config),
            logins: Logins::default(),
            options,
        }
    }

    pub fn active_logins(&self) -> usize {
        locked(&self.logins).len()
    }

    /// Ends every login under way.
    pub fn close(&self) {
        let logins: Vec<Login> = locked(&self.logins).drain().map(|(_, l)| l).collect();
        logins.into_iter().for_each(Login::end);
    }

    fn find(&self, id: &str) -> AccountResult<&Account> {
        self.accounts
            .iter()
            .find(|a| a.id == id)
            .ok_or_else(|| error(AccountErrorCode::NotFound, "no such account"))
    }

    fn command(&self, account: &Account, args: &[&str]) -> Command {
        let mut command = Command::new(&account.executable);
        command
            .args(args)
            .envs(&self.options.env)
            .current_dir("/")
            .kill_on_drop(true);
        command
    }

    async fn status_json(&self, account: &Account) -> Option<Value> {
        let mut child = self
            .command(account, &["auth", "status", "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut stdout = child.stdout.take()?;
        let read = async {
            let mut out = Vec::new();
            (&mut stdout)
                .take(OUTPUT_CAP as u64)
                .read_to_end(&mut out)
                .await
                .ok()?;
            tokio::io::copy(&mut stdout, &mut tokio::io::sink())
                .await
                .ok()?;
            child.wait().await.ok()?;
            serde_json::from_slice::<Value>(&out).ok()
        };
        tokio::time::timeout(self.options.status_timeout, read)
            .await
            .ok()
            .flatten()
            .filter(Value::is_object)
    }

    async fn info(&self, account: &Account) -> AccountInfo {
        let mut info = AccountInfo {
            account: account.id.clone(),
            agents: account.agents.clone(),
            status: AccountStatus::Unknown,
            expires_at: None,
            subscription_type: None,
        };
        let Some(out) = self.status_json(account).await else {
            return info;
        };
        let expires: Option<Timestamp> =
            out["loginExpiresAt"].as_str().and_then(|s| s.parse().ok());
        info.expires_at = expires.map(time::iso);
        info.subscription_type = out["subscriptionType"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        info.status = if out["loggedIn"] != Value::Bool(true) {
            if out["storedClaudeAiLogin"] == Value::Bool(true) {
                AccountStatus::ExpiredRefreshable
            } else {
                AccountStatus::LoggedOut
            }
        } else if expires.is_some_and(|at| {
            at.duration_since(Timestamp::now()).as_secs()
                < i64::try_from(self.options.expiring_within.as_secs()).unwrap_or(i64::MAX)
        }) {
            AccountStatus::Expiring
        } else {
            AccountStatus::LoggedIn
        };
        info
    }

    /// Ends the login with this id, if it is still the account's current one.
    fn drop_login(&self, account: &str, id: &str) {
        let mut logins = locked(&self.logins);
        if logins.get(account).is_some_and(|l| l.id == id)
            && let Some(login) = logins.remove(account)
        {
            login.end();
        }
    }

    /// Starts `claude auth login` as the account's only login.
    fn spawn_login(&self, account: &Account) -> std::io::Result<Spawned> {
        let mut logins = locked(&self.logins);
        if let Some(old) = logins.remove(&account.id) {
            old.end();
        }
        let mut child = self
            .command(account, &["auth", "login", "--claudeai"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let (out_tx, out) = mpsc::channel(8);
        if let Some(stdout) = child.stdout.take() {
            tokio::spawn(forward(stdout, out_tx.clone()));
        }
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(forward(stderr, out_tx));
        }
        let id = format!("{:032x}", rand::random::<u128>());
        let (kill, mut killed) = oneshot::channel();
        let (exit_tx, exited) = watch::channel(None);
        logins.insert(
            account.id.clone(),
            Login {
                id: id.clone(),
                stdin: child.stdin.take(),
                submitting: false,
                kill: Some(kill),
                exited: exited.clone(),
            },
        );
        let (all, account, login, ttl) = (
            self.logins.clone(),
            account.id.clone(),
            id.clone(),
            self.options.login_ttl,
        );
        tokio::spawn(async move {
            let status = tokio::select! {
                status = child.wait() => Some(status),
                _ = &mut killed => None,
                () = tokio::time::sleep(ttl) => None,
            };
            let code = match status {
                Some(status) => status.ok().and_then(|s| s.code()),
                None => {
                    terminate(&mut child).await;
                    None
                }
            };
            {
                let mut all = locked(&all);
                let over = all
                    .get(&account)
                    .is_some_and(|l| l.id == login && (!l.submitting || code.is_none()));
                if over {
                    all.remove(&account);
                }
            }
            // Nobody may be waiting for it.
            let _ = exit_tx.send(Some(code));
        });
        Ok((id, out, exited))
    }
}

#[async_trait]
impl Accounts for AccountsService {
    fn accounts(&self) -> Vec<Account> {
        self.accounts.clone()
    }

    async fn status(&self, account: &str) -> AccountResult<AccountInfo> {
        let account = self.find(account)?;
        Ok(self.info(account).await)
    }

    async fn start_login(&self, account: &str) -> AccountResult<LoginStart> {
        let account = self.find(account)?;
        let no_url = || {
            error(
                AccountErrorCode::NoUrl,
                "Claude did not print a sign-in link",
            )
        };
        let (id, mut out, mut exited) = self.spawn_login(account).map_err(|_| no_url())?;
        let read = async {
            let mut buffer = Vec::new();
            loop {
                tokio::select! {
                    chunk = out.recv() => {
                        let Some(chunk) = chunk else { break };
                        if buffer.len() < OUTPUT_CAP {
                            buffer.extend(chunk);
                        }
                        if let Some(url) = find_url(&String::from_utf8_lossy(&buffer), false) {
                            return Some(url);
                        }
                    }
                    _ = exited.wait_for(Option::is_some) => break,
                }
            }
            find_url(&String::from_utf8_lossy(&buffer), true)
        };
        let url = tokio::time::timeout(self.options.url_timeout, read)
            .await
            .ok()
            .flatten();
        tokio::spawn(async move { while out.recv().await.is_some() {} });
        match url {
            Some(url) => Ok(LoginStart { login_id: id, url }),
            None => {
                self.drop_login(&account.id, &id);
                Err(no_url())
            }
        }
    }

    async fn submit_code(
        &self,
        account: &str,
        login_id: &str,
        code: &str,
    ) -> AccountResult<LoginOutcome> {
        let account = self.find(account)?;
        let code = code.trim();
        let (mut stdin, mut exited) = {
            let mut logins = locked(&self.logins);
            let login = logins
                .get_mut(&account.id)
                .filter(|l| l.id == login_id && !l.submitting)
                .ok_or_else(|| {
                    error(
                        AccountErrorCode::Expired,
                        "This login is no longer active. Start it again.",
                    )
                })?;
            if !code_shape(code) {
                return Err(error(
                    AccountErrorCode::BadInput,
                    "That does not look like a login code",
                ));
            }
            login.submitting = true;
            (login.stdin.take(), login.exited.clone())
        };
        let finished = tokio::time::timeout(self.options.code_timeout, async {
            if let Some(stdin) = stdin.as_mut() {
                // A program that is gone shows in its exit status.
                let _ = stdin.write_all(format!("{code}\n").as_bytes()).await;
            }
            exited
                .wait_for(Option::is_some)
                .await
                .ok()
                .and_then(|status| status.flatten())
        })
        .await;
        self.drop_login(&account.id, login_id);
        let failed = |message: &str| {
            Ok(LoginOutcome {
                ok: false,
                info: None,
                error: Some(message.into()),
            })
        };
        let Ok(status) = finished else {
            return failed("Claude took too long to accept the code. Start the login again.");
        };
        let info = self.info(account).await;
        if status == Some(0)
            && matches!(
                info.status,
                AccountStatus::LoggedIn | AccountStatus::Expiring
            )
        {
            return Ok(LoginOutcome {
                ok: true,
                info: Some(info),
                error: None,
            });
        }
        failed("Claude rejected the code. Start the login again and use a fresh code.")
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    use super::*;

    fn fake() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/fixtures/fake-claude-login.mjs")
    }

    fn config(toml: &[(&str, Option<String>)]) -> Config {
        let agents = toml
            .iter()
            .map(|(id, executable)| crate::config::Agent {
                id: (*id).into(),
                model: None,
                workspace: None,
                models: Vec::new(),
                description: None,
                default: false,
                kind: match executable {
                    Some(executable) => AgentKind::Claude {
                        executable: Some(executable.clone()),
                        permission_mode: "default".into(),
                        append_system_prompt: None,
                    },
                    None => AgentKind::Fake,
                },
            })
            .collect();
        crate::core::catalog::tests::config(agents)
    }

    struct Boot {
        home: tempfile::TempDir,
        accounts: AccountsService,
    }

    fn boot(change: impl FnOnce(&mut AccountsOptions)) -> Boot {
        let home = tempfile::tempdir().unwrap();
        let mut options = AccountsOptions::default();
        options.env.insert(
            "CLAUDE_CONFIG_DIR".into(),
            home.path().display().to_string(),
        );
        change(&mut options);
        let fake = fake().display().to_string();
        let config = config(&[
            ("main", Some(fake.clone())),
            ("plain", None),
            ("second", Some("/x".into())),
        ]);
        Boot {
            accounts: AccountsService::with_options(&config, options),
            home,
        }
    }

    async fn eventually(check: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !check() {
            assert!(Instant::now() < deadline, "timed out");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn alive(home: &Path) -> impl Fn() -> bool + use<> {
        let pid: i32 = std::fs::read_to_string(home.join("login.pid"))
            .unwrap()
            .parse()
            .unwrap();
        move || {
            rustix::process::Pid::from_raw(pid)
                .is_some_and(|p| rustix::process::test_kill_process(p).is_ok())
        }
    }

    #[test]
    fn one_account_for_the_claude_agents() {
        let boot = boot(|_| {});
        assert_eq!(
            boot.accounts.accounts(),
            [Account {
                id: "self".into(),
                executable: fake().display().to_string(),
                agents: vec!["main".into(), "second".into()],
                host: None,
            }]
        );
        assert!(
            AccountsService::new(&config(&[("plain", None)]))
                .accounts()
                .is_empty()
        );
    }

    #[test]
    fn reads_the_sign_in_link_and_ignores_other_hosts() {
        let out = "Opening browser…\nIf the browser didn't open, visit: https://claude.com/cai/oauth/authorize?code=true&x=1\nPaste code here if prompted > ";
        assert_eq!(
            parse_authorize_url(out).as_deref(),
            Some("https://claude.com/cai/oauth/authorize?code=true&x=1")
        );
        assert_eq!(
            parse_authorize_url("visit https://evil.example/phish"),
            None
        );
        assert_eq!(
            parse_authorize_url("visit https://claude.com.evil.example/x"),
            None
        );
    }

    #[tokio::test]
    async fn logs_in_with_a_code_and_never_returns_secrets() {
        let boot = boot(|_| {});
        let before = boot.accounts.status("self").await.unwrap();
        assert_eq!(before.status, AccountStatus::LoggedOut);

        let start = boot.accounts.start_login("self").await.unwrap();
        assert!(
            start
                .url
                .starts_with("https://claude.com/cai/oauth/authorize?")
        );
        let outcome = boot
            .accounts
            .submit_code("self", &start.login_id, " good-code#abc ")
            .await
            .unwrap();
        assert!(outcome.ok, "{outcome:?}");
        let info = outcome.info.unwrap();
        assert_eq!(info.status, AccountStatus::LoggedIn);
        assert_eq!(info.subscription_type.as_deref(), Some("max"));
        assert!(info.expires_at.is_some());
        let shown = serde_json::to_string(&info).unwrap();
        assert!(!shown.contains("sk-ant") && !shown.contains("secret@example"));
        assert!(boot.home.path().join("login.json").exists());
        assert_eq!(boot.accounts.active_logins(), 0);
    }

    #[tokio::test]
    async fn a_wrong_code_fails_and_the_login_must_be_restarted() {
        let boot = boot(|_| {});
        let start = boot.accounts.start_login("self").await.unwrap();
        let outcome = boot
            .accounts
            .submit_code("self", &start.login_id, "wrong-code#zzz")
            .await
            .unwrap();
        assert!(!outcome.ok);
        assert!(!outcome.error.unwrap().contains("wrong-code"));
        let again = boot
            .accounts
            .submit_code("self", &start.login_id, "good-code#abc")
            .await
            .unwrap_err();
        assert_eq!(again.code, AccountErrorCode::Expired);
    }

    #[tokio::test]
    async fn refuses_malformed_codes_and_unknown_accounts() {
        let boot = boot(|_| {});
        let start = boot.accounts.start_login("self").await.unwrap();
        for code in ["has space\nnewline", "", &"a".repeat(3000)] {
            let err = boot
                .accounts
                .submit_code("self", &start.login_id, code)
                .await
                .unwrap_err();
            assert_eq!(err.code, AccountErrorCode::BadInput);
        }
        let err = boot.accounts.status("nobody").await.unwrap_err();
        assert_eq!(err.code, AccountErrorCode::NotFound);
        boot.accounts.close();
    }

    #[tokio::test]
    async fn a_new_login_ends_the_old_one() {
        let boot = boot(|_| {});
        let first = boot.accounts.start_login("self").await.unwrap();
        let first_alive = alive(boot.home.path());
        let second = boot.accounts.start_login("self").await.unwrap();
        assert_ne!(first.login_id, second.login_id);
        assert_eq!(boot.accounts.active_logins(), 1);
        eventually(|| !first_alive()).await;
        let stale = boot
            .accounts
            .submit_code("self", &first.login_id, "good-code#abc")
            .await
            .unwrap_err();
        assert_eq!(stale.code, AccountErrorCode::Expired);
        boot.accounts.close();
    }

    #[tokio::test]
    async fn ends_a_login_that_takes_too_long() {
        let boot = boot(|o| o.login_ttl = Duration::from_secs(3));
        let start = boot.accounts.start_login("self").await.unwrap();
        let running = alive(boot.home.path());
        eventually(|| !running() && boot.accounts.active_logins() == 0).await;
        let err = boot
            .accounts
            .submit_code("self", &start.login_id, "good-code#abc")
            .await
            .unwrap_err();
        assert_eq!(err.code, AccountErrorCode::Expired);
    }

    #[tokio::test]
    async fn says_so_when_no_sign_in_link_appears() {
        let config = config(&[("apps", Some("/bin/cat".into()))]);
        let accounts = AccountsService::with_options(
            &config,
            AccountsOptions {
                url_timeout: Duration::from_millis(300),
                ..Default::default()
            },
        );
        let err = accounts.start_login("self").await.unwrap_err();
        assert_eq!(err.code, AccountErrorCode::NoUrl);
        assert_eq!(accounts.active_logins(), 0);
    }
}
