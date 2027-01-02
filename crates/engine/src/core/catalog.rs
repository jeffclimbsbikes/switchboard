//! An agent's model catalog as clients see it: prices, rankings and the default.

use crate::config::{Agent, Config, Model};
use crate::core::pricing::PriceBook;
use crate::core::rankings::{BenchBoards, with_ranks};
use crate::types::ModelInfo;

#[derive(Clone, Copy, Default)]
pub struct ModelOptions<'a> {
    /// A stored default-model override; ignored unless it is in the agent's catalog.
    pub override_model: Option<&'a str>,
    pub prices: Option<&'a PriceBook>,
    pub bench: Option<&'a BenchBoards>,
}

fn references(config: &Config, of: impl Fn(&Model) -> Vec<String>) -> Vec<String> {
    config
        .agents
        .iter()
        .flat_map(|a| &a.models)
        .flat_map(of)
        .collect()
}

pub fn price_refs(config: &Config) -> Vec<String> {
    references(config, |m| m.price_ref.iter().cloned().collect())
}

pub fn arena_refs(config: &Config) -> Vec<String> {
    references(config, |m| m.arena.clone())
}

pub fn aa_refs(config: &Config) -> Vec<String> {
    references(config, |m| m.aa.iter().cloned().collect())
}

pub fn tbench_refs(config: &Config) -> Vec<String> {
    references(config, |m| m.tbench.iter().cloned().collect())
}

/// A stored override (when still in the catalog) wins, then the agent's own `model`, then the catalog
/// default.
pub fn agent_default_model(agent: &Agent, override_model: Option<&str>) -> Option<String> {
    override_model
        .filter(|o| agent.models.iter().any(|m| m.id == *o))
        .map(str::to_owned)
        .or_else(|| agent.model.clone())
        .or_else(|| {
            agent
                .models
                .iter()
                .find(|m| m.default)
                .map(|m| m.id.clone())
        })
}

/// The live list price when there is one, else the configured one.
pub fn agent_models(agent: &Agent, options: ModelOptions) -> Vec<ModelInfo> {
    let effective = agent_default_model(agent, options.override_model);
    let flagged = agent
        .models
        .iter()
        .any(|m| Some(&m.id) == effective.as_ref());
    let models: Vec<ModelInfo> = agent
        .models
        .iter()
        .map(|m| {
            let live = m
                .price_ref
                .as_deref()
                .and_then(|r| options.prices?.lookup(r));
            let (input, output) = match &live {
                Some(live) => (live.input, live.output),
                None => (m.input_price, m.output_price),
            };
            let priced = input.is_some() || output.is_some();
            ModelInfo {
                id: m.id.clone(),
                label: m.label.clone(),
                description: m.description.clone(),
                input_price: input,
                output_price: output,
                price_source: priced.then(|| live.as_ref().map_or("config", |l| l.source).into()),
                priced_at: live.map(|l| l.fetched_at),
                notes: m.notes.clone(),
                bench: options
                    .bench
                    .and_then(|b| b.lookup(&m.arena, m.aa.as_deref(), m.tbench.as_deref())),
                default: if flagged {
                    Some(&m.id) == effective.as_ref()
                } else {
                    m.default
                },
                ..Default::default()
            }
        })
        .collect();
    match options.bench {
        Some(_) => with_ranks(models),
        None => models,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use crate::config::{AgentKind, Auth, LinkConfig, Notify, UsageConfig};
    use crate::core::pricing::tests::{OLLAMA, book};
    use crate::core::rankings::tests::{Harness, aa_answer, arena_answer};
    use crate::fetch::fake::{FakeFetch, answer};

    /// A config with nothing in it but these agents.
    pub(crate) fn config(agents: Vec<Agent>) -> Config {
        Config {
            listen: ([127, 0, 0, 1], 0).into(),
            public_url: None,
            owner: None,
            state_dir: std::env::temp_dir(),
            max_wait: Duration::from_secs(25),
            idle_park_after: Duration::from_secs(1800),
            max_live_sessions: 10,
            agents,
            workspaces: Vec::new(),
            http_enabled: true,
            auth: Auth::None,
            door: None,
            link: LinkConfig {
                name: "mini".into(),
                listen: ([127, 0, 0, 1], 0).into(),
                listen_given: true,
                address: None,
            },
            notify: Notify {
                telegram: None,
                ntfy_url: None,
                command: None,
                nag_after: Duration::from_secs(600),
            },
            usage: UsageConfig::default(),
            artificial_analysis_key_env: None,
            archive: None,
            machine_clients: BTreeMap::new(),
        }
    }

    fn agent(models: Vec<Model>) -> Agent {
        Agent {
            id: "a".into(),
            model: None,
            workspace: None,
            models,
            description: None,
            default: false,
            background: false,
            kind: AgentKind::Fake,
        }
    }

    fn model(id: &str) -> Model {
        Model {
            id: id.into(),
            ..Default::default()
        }
    }

    fn priced(id: &str, price_ref: &str, input: Option<f64>, output: Option<f64>) -> Model {
        Model {
            price_ref: Some(price_ref.into()).filter(|r: &String| !r.is_empty()),
            input_price: input,
            output_price: output,
            ..model(id)
        }
    }

    #[test]
    fn lists_configured_prices_and_notes() {
        let agent = agent(vec![
            Model {
                label: Some("Kimi".into()),
                default: true,
                ..priced("kimi", "", Some(0.6), Some(2.5))
            },
            Model {
                notes: Some("fast".into()),
                ..model("glm")
            },
        ]);
        assert_eq!(
            agent_models(&agent, ModelOptions::default()),
            [
                ModelInfo {
                    id: "kimi".into(),
                    label: Some("Kimi".into()),
                    input_price: Some(0.6),
                    output_price: Some(2.5),
                    price_source: Some("config".into()),
                    default: true,
                    ..Default::default()
                },
                ModelInfo {
                    id: "glm".into(),
                    notes: Some("fast".into()),
                    ..Default::default()
                },
            ]
        );
    }

    #[test]
    fn the_override_then_the_agents_model_then_the_catalog_default_wins() {
        let mut a = agent(vec![
            model("a"),
            Model {
                default: true,
                ..model("b")
            },
        ]);
        assert_eq!(agent_default_model(&a, None).as_deref(), Some("b"));
        a.model = Some("a".into());
        assert_eq!(agent_default_model(&a, None).as_deref(), Some("a"));
        assert_eq!(agent_default_model(&a, Some("b")).as_deref(), Some("b"));
        assert_eq!(agent_default_model(&a, Some("gone")).as_deref(), Some("a"));
        assert_eq!(agent_default_model(&agent(Vec::new()), None), None);
        let flagged: Vec<bool> = agent_models(&a, ModelOptions::default())
            .iter()
            .map(|m| m.default)
            .collect();
        assert_eq!(flagged, [true, false]);
    }

    #[tokio::test]
    async fn prefers_a_live_price_then_the_configured_one() {
        let agent = agent(vec![
            priced("live", "ollama:glm-5.3", Some(9.0), Some(9.0)),
            priced("fallback", "ollama:missing", Some(3.0), Some(7.0)),
            priced("dashes", "ollama:clef", Some(5.0), None),
            priced("none", "ollama:missing", None, None),
        ]);
        let refs = price_refs(&config(vec![agent.clone()]));
        assert_eq!(refs.len(), 4);
        let refs: Vec<&str> = refs.iter().map(String::as_str).collect();
        let prices = book(&refs, Arc::new(FakeFetch::new(|_| Ok(answer(200, OLLAMA)))));
        prices.refresh().await;
        let models = agent_models(
            &agent,
            ModelOptions {
                prices: Some(&prices),
                ..Default::default()
            },
        );
        let shown: Vec<(Option<f64>, Option<f64>, Option<&str>)> = models
            .iter()
            .map(|m| (m.input_price, m.output_price, m.price_source.as_deref()))
            .collect();
        assert_eq!(
            shown,
            [
                (Some(1.4), Some(4.4), Some("ollama.com/pricing")),
                (Some(3.0), Some(7.0), Some("config")),
                (Some(0.24), None, Some("ollama.com/pricing")),
                (None, None, None),
            ]
        );
        assert_eq!(
            models[0].priced_at.as_deref(),
            Some("2026-01-02T03:04:05.000Z")
        );
        assert_eq!(models[1].priced_at, None);
    }

    #[tokio::test]
    async fn adds_bench_ranks_and_boards() {
        let agent = agent(vec![
            Model {
                arena: vec!["Claude Opus 5.5".into()],
                aa: Some("claude-opus-5-5".into()),
                ..model("big")
            },
            Model {
                arena: vec!["GLM-5.3".into()],
                aa: Some("kimi-k3".into()),
                tbench: Some("GLM-5.3".into()),
                ..model("glm")
            },
            model("plain"),
        ]);
        let mut config = config(vec![agent.clone()]);
        config.artificial_analysis_key_env = Some("AA_KEY".into());
        assert_eq!(arena_refs(&config), ["Claude Opus 5.5", "GLM-5.3"]);
        assert_eq!(aa_refs(&config), ["claude-opus-5-5", "kimi-k3"]);
        assert_eq!(tbench_refs(&config), ["GLM-5.3"]);
        let h = Harness::new(|request| match request.url.host_str() {
            Some("artificialanalysis.ai") => aa_answer(request),
            Some("www.tbench.ai") => answer(200, crate::core::terminal_bench::tests::PAGE),
            _ => arena_answer(request),
        });
        let env = |name: &str| (name == "AA_KEY").then(|| " key ".to_owned());
        let bench = BenchBoards::new(&config, h.db.clone(), h.options.clone(), env);
        assert!(!bench.is_empty());
        bench.refresh().await;
        let models = agent_models(
            &agent,
            ModelOptions {
                bench: Some(&bench),
                ..Default::default()
            },
        );
        let big = models[0].ranks.as_ref().unwrap();
        assert_eq!(
            (big.coding, big.reasoning, big.intelligence, big.speed),
            (Some(1), Some(1), Some(1), Some(1))
        );
        let glm = models[1].ranks.as_ref().unwrap();
        assert_eq!(
            (glm.coding, glm.terminal, glm.intelligence, glm.speed),
            (Some(2), Some(1), None, Some(2))
        );
        assert_eq!((&models[2].bench, &models[2].ranks), (&None, &None));
        let axes: Vec<Vec<String>> = bench.boards().into_iter().map(|b| b.axes).collect();
        assert_eq!(
            axes,
            [
                vec!["coding"],
                vec!["reasoning"],
                vec!["terminal"],
                vec!["intelligence", "speed"]
            ]
        );

        let keyless = BenchBoards::new(&config, h.db.clone(), h.options.clone(), |_| None);
        assert!(
            keyless
                .boards()
                .iter()
                .all(|b| b.label != "Artificial Analysis")
        );
    }
}
