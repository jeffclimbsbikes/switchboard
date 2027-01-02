//! The engine put together: every part with the ones it needs, and the order they start and stop in.

use std::collections::BTreeSet;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::Context;
use async_trait::async_trait;
use jiff::Timestamp;
use tokio::io::BufReader;
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::api::{Accounts, AttentionKind, Caller, Core, Program, Result};
use crate::cli::serve::{Engine, Parts};
use crate::config::{Agent, Config, DoorSocket};
use crate::core::accounts::AccountsService;
use crate::core::archive::{ArchiveHooks, ArchiveService};
use crate::core::attachments::{AttachmentOptions, attachment_note, save_attachments};
use crate::core::catalog::{ModelOptions, agent_default_model, agent_models, price_refs};
use crate::core::history::HistoryService;
use crate::core::names;
use crate::core::notifier::{Notification, Notifier, create_notifier};
use crate::core::pricing::PriceBook;
use crate::core::rankings::{BenchBoards, BoardOptions};
use crate::core::sessions::{DRAIN_LIMIT, SessionManager};
use crate::core::usage::{UsageOptions, UsageRow, UsageService};
use crate::core::{self, Catalog, Files, History, Usage, UsageScope};
use crate::db::Db;
use crate::door::accept::DoorListener;
use crate::drivers::{DriverEvent, create_drivers};
use crate::fetch::{Fetch, HttpsFetch};
use crate::link::{LinkOptions, Linked, Links, Notice, Times};
use crate::types::{
    AgentInfo, AttachmentInput, BenchBoard, DashboardArchive, DriverKind, HistoryQuery,
    HistoryResult, ModelInfo, UsageSnapshot,
};

struct Inbox(AttachmentOptions);

#[async_trait]
impl Files for Inbox {
    async fn save(&self, workspace: &Path, files: &[AttachmentInput]) -> Result<String> {
        let saved = save_attachments(workspace, files, &self.0).await?;
        Ok(attachment_note(&saved))
    }
}

impl Usage for UsageService {
    fn note_rate_limit(&self, event: &DriverEvent, at: &str) {
        Self::note_rate_limit(self, event, at);
    }

    fn record_turn(&self, session: &str, agent: &str, at: &str, event: &DriverEvent) {
        Self::record_turn(self, session, agent, at, event);
    }

    fn hint(&self, claude: bool, ollama: bool) -> Option<String> {
        Self::hint(self, claude, ollama)
    }

    fn snapshot(&self, scope: UsageScope<'_>) -> UsageSnapshot {
        let agents: Vec<(String, DriverKind)> = scope
            .agents
            .iter()
            .map(|a: &AgentInfo| (a.id.clone(), a.driver))
            .collect();
        let rows: Vec<UsageRow> = scope
            .sessions
            .iter()
            .map(|s| UsageRow {
                name: s.name.clone(),
                agent: s.agent.clone(),
                title: s.title.clone(),
                updated_at: s.updated_at.clone(),
                usage: s.usage,
            })
            .collect();
        Self::snapshot(self, &agents, &rows, scope.claude, scope.ollama)
    }

    fn tick(&self) {
        Self::tick(self);
    }
}

struct Models {
    prices: PriceBook,
    bench: BenchBoards,
}

impl Catalog for Models {
    fn default_model(&self, agent: &Agent, chosen: Option<&str>) -> Option<String> {
        agent_default_model(agent, chosen)
    }

    fn models(&self, agent: &Agent, chosen: Option<&str>) -> Vec<ModelInfo> {
        agent_models(
            agent,
            ModelOptions {
                override_model: chosen,
                prices: Some(&self.prices),
                bench: Some(&self.bench),
            },
        )
    }

    fn boards(&self) -> Vec<BenchBoard> {
        self.bench.boards()
    }
}

#[async_trait]
impl History for HistoryService {
    async fn find(&self, query: HistoryQuery, caller: &Caller) -> Result<HistoryResult> {
        Self::find(self, query, caller).await
    }

    fn archive_summary(&self, caller: &Caller) -> Option<DashboardArchive> {
        Self::archive_summary(self, caller)
    }
}

fn announce(notifier: Arc<dyn Notifier>, notification: Notification) {
    tokio::spawn(async move { notifier.notify(notification).await });
}

/// The archive for `switchboard archive`, which holds the state directory itself: no session has an agent.
pub fn archive_alone(config: &Config, db: Db) -> anyhow::Result<Option<ArchiveService>> {
    let notifier = create_notifier(&config.notify, Arc::new(HttpsFetch::new()?));
    Ok(archive(config, db, notifier, None))
}

fn archive(
    config: &Config,
    db: Db,
    notifier: Arc<dyn Notifier>,
    sessions: Option<&SessionManager>,
) -> Option<ArchiveService> {
    let (live, forgetting) = (sessions.cloned(), sessions.cloned());
    let hooks = ArchiveHooks {
        is_live: Arc::new(move |name| live.as_ref().is_some_and(|s| s.is_live(name))),
        forget: forgetting.map(|s| -> crate::core::archive::Forget {
            Arc::new(move |name, updated_at| s.forget(name, updated_at).map_err(|e| e.message))
        }),
        notify: Arc::new(move |text| {
            announce(
                notifier.clone(),
                Notification {
                    session: "archive".into(),
                    kind: AttentionKind::Done,
                    text,
                },
            );
        }),
        now: Arc::new(Timestamp::now),
        home: Some(crate::config::parse::home_dir()),
    };
    ArchiveService::new(config, db, create_drivers(config), hooks)
}

/// Where requests come in, taken before anything starts: an engine that cannot listen must not wake agents. The
/// front door's socket is not among them: without it people here still have their own sessions.
struct Listeners {
    web: Option<TcpListener>,
}

impl Listeners {
    async fn bind(config: &Config) -> anyhow::Result<Self> {
        let web = if config.http_enabled {
            let listener = TcpListener::bind(config.listen)
                .await
                .with_context(|| format!("cannot listen on {}", config.listen))?;
            Some(listener)
        } else {
            None
        };
        Ok(Self { web })
    }
}

struct Running {
    config: Arc<Config>,
    db: Db,
    sessions: SessionManager,
    linked: Arc<Linked>,
    accounts: Arc<AccountsService>,
    usage: Arc<UsageService>,
    models: Arc<Models>,
    archive: Option<ArchiveService>,
    listeners: Mutex<Option<Listeners>>,
    /// Why the front door cannot pass anything on.
    door_problem: Arc<Mutex<Option<String>>>,
    serving: tokio::sync::Mutex<JoinSet<()>>,
    stop: CancellationToken,
}

/// Everything, for `serve`: listening already, answering from [`Engine::open`] on.
pub async fn listening(config: Arc<Config>) -> anyhow::Result<Parts> {
    let listeners = Listeners::bind(&config).await?;
    assemble(config, Some(listeners)).await
}

/// Everything but the listeners, for `stdio`.
pub async fn quiet(config: Arc<Config>) -> anyhow::Result<Parts> {
    assemble(config, None).await
}

async fn assemble(config: Arc<Config>, listeners: Option<Listeners>) -> anyhow::Result<Parts> {
    let db = Db::open(&config.database())?;
    let fetch: Arc<dyn Fetch> = Arc::new(HttpsFetch::new()?);
    let notifier = create_notifier(&config.notify, fetch.clone());
    let usage = Arc::new(UsageService::new(
        &config,
        db.clone(),
        UsageOptions::new(fetch.clone()),
    )?);
    crate::core::rankings::migrate(&db.lock())?;
    let models = Arc::new(Models {
        prices: PriceBook::new(&price_refs(&config), fetch.clone()),
        bench: BenchBoards::new(&config, db.clone(), BoardOptions::new(fetch), |name| {
            std::env::var(name).ok()
        }),
    });
    let history = config
        .archive
        .is_some()
        .then(|| -> Arc<dyn History> { Arc::new(HistoryService::new(&config, db.clone())) });
    let sessions = SessionManager::open(core::Deps {
        config: config.clone(),
        db: db.clone(),
        drivers: create_drivers(&config),
        notifier: notifier.clone(),
        files: Arc::new(Inbox(AttachmentOptions::default())),
        usage: usage.clone(),
        catalog: models.clone(),
        history,
    })
    .await?;
    let accounts = Arc::new(AccountsService::new(&config));
    let linked = Linked::new(LinkOptions {
        config: config.link.clone(),
        owner: config.owner.clone(),
        account: crate::net::account().map_or_else(|| "unknown".into(), |a| a.name),
        state_dir: config.state_dir.clone(),
        db: db.clone(),
        core: Arc::new(sessions.clone()),
        accounts: accounts.clone(),
        max_wait: config.max_wait,
        pick_name: Arc::new(|used| {
            names::pick_name(&used.iter().cloned().collect::<BTreeSet<String>>())
        }),
        notify: {
            let notifier = notifier.clone();
            Arc::new(move |notice: Notice| {
                announce(
                    notifier.clone(),
                    Notification {
                        session: notice.session,
                        kind: notice.attention.kind,
                        text: notice.attention.text,
                    },
                );
            })
        },
        archive: config.archive.as_ref().map(|a| a.dir.clone()),
        programs: config
            .machine_clients
            .iter()
            .map(|(name, client)| Program {
                name: name.clone(),
                agents: client.agents.clone(),
                workspaces: client.workspaces.clone(),
            })
            .collect(),
        times: Times::default(),
    })?;
    let archive = archive(&config, db.clone(), notifier, Some(&sessions));
    let core: Arc<dyn Core> = linked.fleet();
    let links: Arc<dyn Links> = linked.clone();
    let engine = Arc::new(Running {
        config,
        db,
        sessions,
        linked,
        accounts,
        usage,
        models,
        archive,
        listeners: Mutex::new(listeners),
        door_problem: Arc::default(),
        serving: tokio::sync::Mutex::default(),
        stop: CancellationToken::new(),
    });
    Ok(Parts {
        core,
        links,
        engine,
    })
}

const DOOR_AGAIN: Duration = Duration::from_secs(10);

fn reach_door(door: &DoorSocket, problem: &Mutex<Option<String>>) -> Option<DoorListener> {
    let bound = DoorListener::bind(door);
    let now = bound.as_ref().err().map(|e| {
        format!("The front door cannot reach this engine, so nobody gets in through it: {e:#}")
    });
    let mut problem = problem.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(now) = now.as_ref().filter(|now| problem.as_ref() != Some(now)) {
        tracing::error!("{now}");
    }
    *problem = now;
    bound.ok()
}

/// Serves the front door from the moment its account and directory are there.
async fn serve_door(
    mut listener: Option<DoorListener>,
    door: DoorSocket,
    pages: axum::Router,
    problem: Arc<Mutex<Option<String>>>,
    stop: CancellationToken,
) {
    loop {
        if let Some(listener) = listener {
            return listener.serve(pages, stop).await;
        }
        tokio::select! {
            () = stop.cancelled() => return,
            () = tokio::time::sleep(DOOR_AGAIN) => {}
        }
        listener = reach_door(&door, &problem);
    }
}

impl Running {
    fn pages(&self) -> crate::http::Deps {
        let fleet = self.linked.fleet();
        crate::http::Deps {
            config: self.config.clone(),
            db: self.db.clone(),
            core: fleet.clone(),
            accounts: fleet as Arc<dyn Accounts>,
            links: self.linked.clone(),
        }
    }
}

#[async_trait]
impl Engine for Running {
    async fn open(&self) -> anyhow::Result<()> {
        let listeners = self
            .listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let mut serving = self.serving.lock().await;
        self.linked.dial();
        self.linked.settled().await;
        if let Some(Listeners { web }) = listeners {
            if let Some(web) = web {
                let app = crate::http::app(self.pages())?;
                crate::cli::log(&format!("listening on http://{}", web.local_addr()?));
                if let Some(warning) = crate::control::checks::open_web_port(&self.config) {
                    crate::cli::log(&format!("warning: {warning}"));
                }
                serving.spawn(crate::http::serve(web, app, self.stop.clone()));
            }
            if let Some(door) = self.config.door.clone() {
                let pages = crate::http::pages(self.pages());
                let (stop, problem) = (self.stop.clone(), self.door_problem.clone());
                let first = reach_door(&door, &problem);
                serving.spawn(serve_door(first, door, pages, problem, stop));
            }
            self.linked.listen();
        }
        self.usage.start();
        self.models.prices.start();
        self.models.bench.start();
        if let Some(archive) = &self.archive {
            archive.start();
        }
        Ok(())
    }

    fn drain(&self) -> Pin<Box<dyn Future<Output = Vec<String>> + Send + '_>> {
        Box::pin(self.sessions.drain(DRAIN_LIMIT))
    }

    fn problems(&self) -> Vec<String> {
        let door = self.door_problem.lock();
        let door = door.unwrap_or_else(PoisonError::into_inner).clone();
        door.into_iter().collect()
    }

    fn quiet(&self) -> bool {
        // Codes and logins under way are only in memory.
        let pairing = self.linked.upstream();
        self.sessions.quiet()
            && self.accounts.active_logins() == 0
            && !self
                .archive
                .as_ref()
                .is_some_and(ArchiveService::is_running)
            && pairing.invitation.is_none()
            && pairing.request.is_none()
    }

    async fn close(&self) {
        self.stop.cancel();
        self.usage.stop();
        self.models.prices.stop();
        self.models.bench.stop();
        if let Some(archive) = &self.archive {
            archive.stop();
        }
        self.accounts.close();
        let mut serving = self.serving.lock().await;
        while serving.join_next().await.is_some() {}
        self.linked.shutdown().await;
        self.sessions.shutdown().await;
    }

    async fn stdio(&self) -> anyhow::Result<()> {
        let mcp = crate::mcp::Mcp::new(self.linked.fleet(), self.config.max_wait);
        let caller = Caller {
            email: self.config.owner.clone(),
            program: None,
        };
        let input = BufReader::new(tokio::io::stdin());
        let server = Arc::new(crate::mcp::Local { mcp, caller });
        crate::mcp::stdio(server, input, tokio::io::stdout()).await?;
        Ok(())
    }
}
