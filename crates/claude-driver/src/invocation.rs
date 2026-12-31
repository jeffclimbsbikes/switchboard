//! How to start `claude`: directly, as another user through sudo, or on another host through ssh.
//! Mirrors `src/drivers/run-as.ts` and `src/drivers/ssh.ts`, which do the same for other agents.

use std::collections::BTreeMap;

use crate::protocol::Start;

#[derive(Debug, PartialEq)]
pub struct Invocation {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: String,
}

const REMOTE_SCRIPT: &str = concat!(
    r#"case "$0" in "~") d=$HOME;; "~/"*) d=$HOME/${0#"~/"};; *) d=$0;; esac"#,
    "\n",
    r#"cd "$d" || { echo "switchboard: cannot cd to $d" >&2; exit 1; }"#,
    "\n",
    r#"case "$1" in "~/"*) c=$HOME/${1#"~/"}; shift; exec "$c" "$@";; esac"#,
    "\n",
    r#"exec "$@""#,
);

pub fn claude_args(start: &Start) -> Vec<String> {
    let mut args: Vec<String> = [
        "--output-format",
        "stream-json",
        "--verbose",
        "--input-format",
        "stream-json",
        "--permission-prompt-tool=stdio",
    ]
    .map(String::from)
    .into();
    args.push(format!("--permission-mode={}", start.permission_mode));
    if let Some(model) = start.model.as_deref().filter(|m| !m.is_empty()) {
        args.push(format!("--model={model}"));
    }
    if let Some(resume) = start.resume.as_deref().filter(|r| !r.is_empty()) {
        args.push(format!("--resume={resume}"));
    }
    if start.permission_mode == "bypassPermissions" {
        args.push("--allow-dangerously-skip-permissions".into());
    }
    args
}

fn forwarded(key: &str) -> bool {
    ["CLAUDE_", "ANTHROPIC_", "SWITCHBOARD_"]
        .iter()
        .any(|prefix| key.starts_with(prefix))
}

/// What another user or host gets: claude's own variables, then whatever configuration set.
fn passthrough(start: &Start, with_path: bool) -> BTreeMap<&str, &str> {
    start
        .env
        .iter()
        .filter(|(key, _)| forwarded(key) || (with_path && *key == "PATH"))
        .chain(&start.explicit_env)
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect()
}

pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

fn is_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub fn invocation(start: &Start) -> Invocation {
    let args = claude_args(start);
    if let Some(ssh) = &start.ssh {
        let mut words: Vec<String> = passthrough(start, false)
            .into_iter()
            .filter(|(key, _)| is_env_name(key))
            .map(|(key, value)| format!("{key}={}", shell_quote(value)))
            .collect();
        if !words.is_empty() {
            words.insert(0, "env".into());
        }
        let remote = ["bash", "-lc", REMOTE_SCRIPT, &start.cwd, &start.executable];
        words.extend(
            remote
                .into_iter()
                .chain(args.iter().map(String::as_str))
                .map(shell_quote),
        );
        // ssh joins its arguments into one string for the remote shell, so it gets exactly one.
        let mut ssh_args: Vec<String> = [
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "ServerAliveInterval=30",
            "-o",
            "ServerAliveCountMax=3",
            &ssh.host,
            "--",
        ]
        .map(String::from)
        .into();
        ssh_args.push(words.join(" "));
        return Invocation {
            program: ssh.ssh_path.clone().unwrap_or_else(|| "ssh".into()),
            args: ssh_args,
            cwd: "/".into(),
        };
    }
    if let Some(run_as) = &start.run_as {
        let mut sudo_args: Vec<String> = ["-n", "-u", &run_as.user, "-H", "--", "env"]
            .map(String::from)
            .into();
        sudo_args.extend(
            passthrough(start, true)
                .into_iter()
                .map(|(key, value)| format!("{key}={value}")),
        );
        sudo_args.extend(
            [
                "bash",
                "-c",
                r#"cd "$0" && exec "$@""#,
                &start.cwd,
                &start.executable,
            ]
            .map(String::from),
        );
        sudo_args.extend(args);
        return Invocation {
            program: run_as.sudo_path.clone().unwrap_or_else(|| "sudo".into()),
            args: sudo_args,
            cwd: "/".into(),
        };
    }
    Invocation {
        program: start.executable.clone(),
        args,
        cwd: start.cwd.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{RunAs, Ssh};

    fn start() -> Start {
        let env = [
            ("PATH", "/bin"),
            ("HOME", "/home/owner"),
            ("CLAUDE_X", "it's"),
            ("ANTHROPIC_Y", "k"),
            ("SWITCHBOARD_Z", "s"),
            ("AWS_SECRET", "no"),
            ("CLAUDE", "no"),
        ];
        Start {
            executable: "claude".into(),
            cwd: "/w".into(),
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            explicit_env: [("EXTRA".to_string(), "1".to_string())].into(),
            permission_mode: "default".into(),
            ..Start::default()
        }
    }

    #[test]
    fn arguments_follow_the_options() {
        let plain = claude_args(&start());
        assert_eq!(plain.last().unwrap(), "--permission-mode=default");
        let full = claude_args(&Start {
            permission_mode: "bypassPermissions".into(),
            model: Some("haiku".into()),
            resume: Some("abc".into()),
            ..start()
        });
        assert_eq!(
            full[full.len() - 4..],
            [
                "--permission-mode=bypassPermissions",
                "--model=haiku",
                "--resume=abc",
                "--allow-dangerously-skip-permissions"
            ]
        );
    }

    #[test]
    fn sudo_gets_the_environment_back_through_env() {
        let inv = invocation(&Start {
            run_as: Some(RunAs {
                user: "alice".into(),
                sudo_path: None,
            }),
            ..start()
        });
        assert_eq!((inv.program.as_str(), inv.cwd.as_str()), ("sudo", "/"));
        assert_eq!(
            inv.args[..15],
            [
                "-n",
                "-u",
                "alice",
                "-H",
                "--",
                "env",
                "ANTHROPIC_Y=k",
                "CLAUDE_X=it's",
                "EXTRA=1",
                "PATH=/bin",
                "SWITCHBOARD_Z=s",
                "bash",
                "-c",
                r#"cd "$0" && exec "$@""#,
                "/w"
            ]
        );
        assert_eq!(inv.args[15], "claude");
    }

    #[test]
    fn ssh_gets_one_quoted_string_without_the_local_path() {
        let inv = invocation(&Start {
            ssh: Some(Ssh {
                host: "me@build-box".into(),
                ssh_path: None,
            }),
            ..start()
        });
        assert_eq!(inv.args.len(), 10);
        assert_eq!(inv.args[7..9], ["me@build-box", "--"]);
        let cmd = &inv.args[9];
        assert!(cmd.starts_with(
            r"env ANTHROPIC_Y='k' CLAUDE_X='it'\''s' EXTRA='1' SWITCHBOARD_Z='s' 'bash' '-lc' "
        ));
        assert!(cmd.contains("'/w' 'claude' '--output-format'"));
        assert!(!cmd.contains("PATH="));
    }

    #[test]
    fn quotes_and_names() {
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert!(is_env_name("_A1"));
        for bad in ["", "1A", "A B", "A;B"] {
            assert!(!is_env_name(bad), "{bad}");
        }
    }
}
