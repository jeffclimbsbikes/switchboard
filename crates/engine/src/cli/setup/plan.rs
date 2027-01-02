//! What setup will do: a pure function of what is there and what was asked for.

use std::path::PathBuf;

use super::Tool;
use super::edit::{Changes, NewAgent};
use crate::link::UpstreamState;

/// What can keep the engine running here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Manager {
    Systemd {
        /// A unit for this program and config is already there.
        unit_current: bool,
        enabled: bool,
        /// A unit `brew services` made is switched on or running; the value is its process, or 0.
        brew: Option<u32>,
        /// What is switched on runs this config's state directory, not another one's.
        ours: bool,
        lingering: bool,
    },
    /// The Mac app registers the engine itself; a second launch agent would fight it.
    App(PathBuf),
    None(&'static str),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Engine {
    pub pid: u32,
    pub service: bool,
    /// It answers in a way this program cannot read: an older one.
    pub old: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Current {
    /// Workspace id and folder, in file order.
    pub folders: Vec<(String, PathBuf)>,
    /// Ids of the agents that are this tool.
    pub agents: Vec<(Tool, String)>,
    pub owner: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Present {
    /// `None` when there is no config yet.
    pub config: Option<Current>,
    pub manager: Manager,
    pub engine: Option<Engine>,
    pub upstream: UpstreamState,
}

impl Present {
    pub fn service_on(&self) -> bool {
        match &self.manager {
            Manager::Systemd { enabled, brew, .. } => *enabled || brew.is_some(),
            Manager::App(_) => self.engine.as_ref().is_some_and(|e| e.service),
            Manager::None(_) => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answers {
    pub folders: Vec<PathBuf>,
    pub agents: Vec<NewAgent>,
    pub owner: Option<String>,
    /// `None` leaves it as it is.
    pub service: Option<bool>,
    pub linger: bool,
    pub control: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Config(Changes),
    WriteUnit,
    Enable,
    Disable,
    Linger,
    /// Switches off the unit `brew services` made, so that ours takes over.
    RetireBrew,
    /// Makes the running service read the new config.
    Restart,
    OpenApp(PathBuf),
    /// Show a code so that another switchboard can ask.
    OpenControl,
    Uninvite,
    Leave,
}

fn config_changes(present: &Present, answers: &Answers) -> Changes {
    let Some(now) = &present.config else {
        return Changes {
            add_folders: answers.folders.clone(),
            add_agents: answers.agents.clone(),
            owner: answers.owner.clone().map(Some),
            ..Default::default()
        };
    };
    let wanted = |tool: Tool| answers.agents.iter().any(|a| a.tool == tool);
    Changes {
        add_folders: answers
            .folders
            .iter()
            .filter(|f| !now.folders.iter().any(|(_, path)| path == *f))
            .cloned()
            .collect(),
        remove_folders: now
            .folders
            .iter()
            .filter(|(_, path)| !answers.folders.contains(path))
            .map(|(id, _)| id.clone())
            .collect(),
        add_agents: answers
            .agents
            .iter()
            .filter(|a| !now.agents.iter().any(|(tool, _)| *tool == a.tool))
            .cloned()
            .collect(),
        remove_agents: now
            .agents
            .iter()
            .filter(|(tool, _)| !wanted(*tool))
            .map(|(_, id)| id.clone())
            .collect(),
        owner: (answers.owner != now.owner).then(|| answers.owner.clone()),
        ..Default::default()
    }
}

pub fn plan(present: &Present, answers: &Answers) -> Vec<Step> {
    let mut steps = Vec::new();
    let changes = config_changes(present, answers);
    let config_changes = !changes.is_empty();
    if config_changes {
        steps.push(Step::Config(changes));
    }
    // Whether a step here (re)starts the service anyway, so it needs no restart of its own.
    let mut starts = false;
    let mut unit_changes = false;
    // Two are seen to without being asked: this config's service that is switched on and does not answer, and an
    // old engine under Homebrew's unit, which restarting ours would not replace.
    let unasked = match (&present.manager, &present.engine) {
        (Manager::Systemd { ours, .. }, None) => *ours && present.service_on(),
        (Manager::Systemd { brew, .. }, Some(engine)) => {
            engine.old && brew.is_some_and(|pid| pid > 0)
        }
        _ => false,
    };
    let service = answers.service.or(unasked.then_some(true));
    match (&present.manager, service) {
        (
            Manager::Systemd {
                unit_current,
                enabled,
                brew,
                lingering,
                ..
            },
            Some(true),
        ) => {
            unit_changes = !unit_current;
            if unit_changes {
                steps.push(Step::WriteUnit);
            }
            if answers.linger && !lingering {
                steps.push(Step::Linger);
            }
            if brew.is_some() {
                steps.push(Step::RetireBrew);
            }
            // Also one that is enabled and not running.
            if !enabled || brew.is_some() || present.engine.is_none() {
                steps.push(Step::Enable);
                starts = true;
            }
        }
        (Manager::Systemd { .. }, Some(false)) if present.service_on() => steps.push(Step::Disable),
        (Manager::App(app), Some(true)) if !present.service_on() => {
            steps.push(Step::OpenApp(app.clone()));
        }
        _ => {}
    }
    let serving = present.engine.as_ref().is_some_and(|e| e.service);
    let old = present.engine.as_ref().is_some_and(|e| e.old);
    if serving
        && answers.service != Some(false)
        && !starts
        && (config_changes || unit_changes || old)
    {
        steps.push(Step::Restart);
    }
    let upstream = &present.upstream;
    let open = upstream.invitation.is_some() || upstream.request.is_some();
    match answers.control {
        Some(true) if upstream.upstream.is_none() => steps.push(Step::OpenControl),
        Some(false) if upstream.upstream.is_some() => steps.push(Step::Leave),
        Some(false) if open => steps.push(Step::Uninvite),
        _ => {}
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::{Invitation, Upstream};

    fn systemd(unit_current: bool, enabled: bool, lingering: bool) -> Manager {
        Manager::Systemd {
            unit_current,
            enabled,
            brew: None,
            ours: true,
            lingering,
        }
    }

    fn fresh(manager: Manager) -> Present {
        Present {
            config: None,
            manager,
            engine: None,
            upstream: UpstreamState::default(),
        }
    }

    fn answers() -> Answers {
        Answers {
            folders: vec!["/srv/app".into()],
            agents: vec![NewAgent {
                tool: Tool::Claude,
                executable: "/bin/claude".into(),
            }],
            owner: None,
            service: Some(true),
            linger: true,
            control: Some(false),
        }
    }

    fn set_up() -> Present {
        Present {
            config: Some(Current {
                folders: vec![("app".into(), "/srv/app".into())],
                agents: vec![(Tool::Claude, "claude".into())],
                owner: None,
            }),
            manager: systemd(true, true, true),
            engine: Some(Engine {
                pid: 7,
                service: true,
                old: false,
            }),
            upstream: UpstreamState::default(),
        }
    }

    #[test]
    fn a_first_run_writes_the_config_then_the_service_then_shows_a_code() {
        let mut wanted = answers();
        wanted.control = Some(true);
        let steps = plan(&fresh(systemd(false, false, false)), &wanted);
        assert!(matches!(steps[0], Step::Config(_)));
        assert_eq!(
            steps[1..],
            [
                Step::WriteUnit,
                Step::Linger,
                Step::Enable,
                Step::OpenControl
            ]
        );
    }

    #[test]
    fn running_again_with_the_same_answers_does_nothing() {
        assert_eq!(plan(&set_up(), &answers()), []);
    }

    #[test]
    fn a_new_folder_edits_the_config_and_restarts_only_a_service() {
        let mut wanted = answers();
        wanted.folders.push("/srv/api".into());
        let steps = plan(&set_up(), &wanted);
        let Step::Config(changes) = &steps[0] else {
            panic!("{steps:?}");
        };
        assert_eq!(changes.add_folders, [PathBuf::from("/srv/api")]);
        assert!(changes.add_agents.is_empty() && changes.remove_folders.is_empty());
        assert_eq!(steps[1..], [Step::Restart]);

        let mut by_hand = set_up();
        by_hand.manager = systemd(false, false, false);
        by_hand.engine = Some(Engine {
            pid: 7,
            service: false,
            old: false,
        });
        wanted.service = Some(false);
        assert_eq!(plan(&by_hand, &wanted).len(), 1);
    }

    #[test]
    fn an_engine_too_old_to_read_is_restarted() {
        let mut present = set_up();
        present.engine.as_mut().unwrap().old = true;
        assert_eq!(plan(&present, &answers()), [Step::Restart]);
        let mut unasked = answers();
        unasked.service = None;
        assert_eq!(plan(&present, &unasked), [Step::Restart]);
    }

    #[test]
    fn a_service_that_is_on_and_silent_is_started_without_being_asked() {
        let mut present = set_up();
        present.engine = None;
        let mut unasked = answers();
        (unasked.service, unasked.linger) = (None, false);
        assert_eq!(plan(&present, &unasked), [Step::Enable]);
        present.manager = systemd(true, false, true);
        assert_eq!(plan(&present, &unasked), []);
    }

    #[test]
    fn another_configs_service_is_not_repointed_unasked() {
        let mut present = set_up();
        present.engine = None;
        let Manager::Systemd {
            ours, unit_current, ..
        } = &mut present.manager
        else {
            unreachable!()
        };
        (*ours, *unit_current) = (false, false);
        let mut unasked = answers();
        (unasked.service, unasked.linger) = (None, false);
        assert_eq!(plan(&present, &unasked), []);
    }

    #[test]
    fn an_old_engine_under_homebrews_unit_is_taken_over_unasked() {
        let mut present = set_up();
        present.manager = Manager::Systemd {
            unit_current: false,
            enabled: false,
            brew: Some(7),
            ours: true,
            lingering: true,
        };
        present.engine.as_mut().unwrap().old = true;
        let mut unasked = answers();
        (unasked.service, unasked.linger) = (None, false);
        assert_eq!(
            plan(&present, &unasked),
            [Step::WriteUnit, Step::RetireBrew, Step::Enable]
        );
    }

    #[test]
    fn a_unit_homebrew_made_is_taken_over() {
        let mut present = set_up();
        present.manager = Manager::Systemd {
            unit_current: false,
            enabled: false,
            brew: Some(7),
            ours: true,
            lingering: true,
        };
        assert!(present.service_on());
        assert_eq!(
            plan(&present, &answers()),
            [Step::WriteUnit, Step::RetireBrew, Step::Enable]
        );
        let mut no = answers();
        no.service = Some(false);
        assert_eq!(plan(&present, &no), [Step::Disable]);
    }

    #[test]
    fn saying_no_turns_off_what_was_on() {
        let mut present = set_up();
        present.upstream.upstream = Some(Upstream {
            name: "homeserver".into(),
            owner: None,
            account: "alex".into(),
            since: String::new(),
            connected: true,
            others: None,
            reason: None,
            above: None,
        });
        let mut wanted = answers();
        wanted.service = Some(false);
        assert_eq!(plan(&present, &wanted), [Step::Disable, Step::Leave]);
        present.upstream = UpstreamState {
            invitation: Some(Invitation {
                address: String::new(),
                also: Vec::new(),
                code: String::new(),
                expires_at: String::new(),
            }),
            ..Default::default()
        };
        wanted.service = Some(true);
        assert_eq!(plan(&present, &wanted), [Step::Uninvite]);
    }

    #[test]
    fn on_a_mac_the_app_is_opened_and_nothing_else_registers_the_engine() {
        let app = PathBuf::from("/Applications/Switchboard.app");
        let steps = plan(&fresh(Manager::App(app.clone())), &answers());
        assert_eq!(steps[1..], [Step::OpenApp(app)]);
        let none = plan(&fresh(Manager::None("")), &answers());
        assert_eq!(none.len(), 1);
    }
}
