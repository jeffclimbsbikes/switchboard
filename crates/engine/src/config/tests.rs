use super::*;

const MINIMAL: &str = "[agents.claude]\ndriver = \"claude\"\n[workspaces]\napp = \"/srv/app\"\n";

fn ok(text: &str) -> Config {
    parse(text).unwrap_or_else(|e| panic!("{e}"))
}

/// The minimal config with `top` keys before it and `tables` after.
fn with(top: &str, tables: &str) -> Result<Config, ConfigError> {
    parse(&format!("{top}\n{MINIMAL}\n{tables}"))
}

fn refused(top: &str, tables: &str) -> String {
    with(top, tables).unwrap_err().to_string()
}

#[track_caller]
fn says(error: &str, line: &str) {
    assert!(error.contains(line), "no {line:?} in:\n{error}");
}

#[test]
fn fills_defaults() {
    let c = ok(MINIMAL);
    assert_eq!(c.listen.to_string(), "127.0.0.1:8787");
    assert_eq!(c.max_wait, Duration::from_secs(25));
    assert_eq!(c.idle_park_after, Duration::from_secs(1800));
    assert_eq!(c.max_live_sessions, 10);
    assert_eq!(c.auth, Auth::None);
    assert_eq!(c.notify.nag_after, Duration::from_secs(600));
    assert_eq!(c.state_dir, home_dir().join(".local/state/switchboard"));
    assert!(!c.http_enabled && c.door.is_none() && c.archive.is_none() && c.owner.is_none());
    assert!(c.usage.ollama_key_env.is_none() && c.usage.claude_probe.is_none());
    assert_eq!(c.link.listen.to_string(), "0.0.0.0:8788");
    assert!(!c.link.name.is_empty() && !c.link.name.contains(['.', '/']));
    assert_eq!(c.workspaces[0].path, PathBuf::from("/srv/app"));
    assert!(c.workspaces[0].default);
}

#[test]
fn keeps_agents_and_workspaces_in_file_order() {
    let c = ok(
        "[agents.zed]\ndriver = \"claude\"\n[agents.abe]\ndriver = \"fake\"\ndefault = true\n[workspaces]\nz = \"/z\"\na = { path = \"/a\", default = true }\nm = { path = \"/m\", default = true }\n",
    );
    let ids: Vec<&str> = c.agents.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(ids, ["zed", "abe"]);
    assert_eq!([c.agents[0].default, c.agents[1].default], [false, true]);
    let workspaces: Vec<(&str, bool)> = c
        .workspaces
        .iter()
        .map(|w| (w.id.as_str(), w.default))
        .collect();
    assert_eq!(workspaces, [("z", false), ("a", true), ("m", false)]);
}

#[test]
fn reads_every_driver() {
    let c = ok(r#"
[agents.c]
driver = "claude"
executable = "~/bin/claude"
model = "opus"
permission_mode = "plan"
append_system_prompt = "hi"
description = "Careful"
[agents.a]
driver = "acp"
command = ["opencode", "acp"]
env = { X = "1" }
[workspaces]
w = { path = "~/src", description = "The site" }
"#);
    let AgentKind::Claude {
        executable,
        permission_mode,
        append_system_prompt,
    } = &c.agents[0].kind
    else {
        panic!("not claude");
    };
    assert_eq!(
        executable.as_deref(),
        home_dir().join("bin/claude").to_str()
    );
    assert_eq!(permission_mode, "plan");
    assert_eq!(append_system_prompt.as_deref(), Some("hi"));
    assert_eq!(c.agents[0].model.as_deref(), Some("opus"));
    let AgentKind::Acp { command, env } = &c.agents[1].kind else {
        panic!("not acp");
    };
    assert_eq!(command, &["opencode", "acp"]);
    assert_eq!(env["X"], "1");
    assert_eq!(c.workspaces[0].path, home_dir().join("src"));
}

#[test]
fn reports_every_problem_together_one_line_each() {
    let error = parse("max_wait = \"soon\"\nmax_live_sessions = 0\n[agents]\n").unwrap_err();
    let text = error.to_string();
    assert!(
        text.starts_with("invalid switchboard config:\n  "),
        "{text}"
    );
    says(&text, "\n  max_wait: Invalid input");
    says(
        &text,
        "\n  max_live_sessions: Too small: expected number to be >0",
    );
    says(&text, "\n  agents: configure at least one agent");
    says(
        &text,
        "\n  workspaces: Invalid input: expected record, received undefined",
    );
}

#[test]
fn names_the_path_of_a_bad_value() {
    let error = refused(
        "listen = 5\nowner = \"nope\"\npublic_url = \"not a url\"",
        "[agents.b]\ndriver = \"acp\"\ncommand = []\n[agents.c]\ndriver = \"gemini\"\n[agents.d]\ndriver = \"claude\"\npermission_mode = \"yolo\"\n",
    );
    says(
        &error,
        "listen: Invalid input: expected string, received number",
    );
    says(&error, "owner: Invalid email address");
    says(&error, "public_url: Invalid URL");
    says(
        &error,
        "agents.b.command: Too small: expected array to have >=1 items",
    );
    says(&error, "agents.c.driver: Invalid discriminator value");
    says(&error, "agents.d.permission_mode: Invalid option");
}

#[test]
fn limits_descriptions_to_300_characters() {
    let long = "x".repeat(301);
    let error = refused(
        "",
        &format!("[agents.b]\ndriver = \"fake\"\ndescription = \"{long}\"\n"),
    );
    says(
        &error,
        "agents.b.description: Too big: expected string to have <=300 characters",
    );
    let fits = "x".repeat(300);
    with(
        "",
        &format!("[agents.b]\ndriver = \"fake\"\ndescription = \"{fits}\"\n"),
    )
    .unwrap();
}

#[test]
fn parses_durations() {
    let c = with(
        "max_wait = \"10s\"\nidle_park_after = 1500",
        "[notify]\nnag_after = \"2h\"",
    )
    .unwrap();
    assert_eq!(c.max_wait, Duration::from_secs(10));
    assert_eq!(c.idle_park_after, Duration::from_millis(1500));
    assert_eq!(c.notify.nag_after, Duration::from_secs(7200));
    for bad in ["\"10\"", "\"s\"", "-1", "\"1w\"", "1.5"] {
        says(&refused(&format!("max_wait = {bad}"), ""), "max_wait:");
    }
}

#[test]
fn says_so_when_the_file_is_not_toml() {
    let error = parse("listen = [").unwrap_err();
    assert!(matches!(error, ConfigError::Syntax(_)));
    says(&error.to_string(), "TOML");
}

#[test]
fn a_file_that_cannot_be_read_is_named() {
    let error = load(Path::new("/nowhere/at/all.toml")).unwrap_err();
    says(&format!("{error:#}"), "/nowhere/at/all.toml");
}

fn catalog(models: &str, extra: &str) -> Result<Config, ConfigError> {
    with(
        "",
        &format!("[agents.oc]\ndriver = \"acp\"\ncommand = [\"oc\"]\n{extra}\nmodels = {models}\n"),
    )
}

#[test]
fn reads_the_model_catalog() {
    let c = catalog(
        r#"[{ id = "a", label = "A", input_price = 1, output_price = 2.5, price_ref = "ollama:a", arena = "A", default = true }, { id = "b", notes = "fast", arena = ["x", "y"] }]"#,
        "",
    )
    .unwrap();
    let models = &c.agent("oc").unwrap().models;
    assert_eq!(models[0].input_price, Some(1.0));
    assert_eq!(models[0].output_price, Some(2.5));
    assert_eq!(models[0].arena, ["A"]);
    assert!(models[0].default);
    assert_eq!(models[1].notes.as_deref(), Some("fast"));
    assert_eq!(models[1].arena, ["x", "y"]);
}

#[test]
fn rejects_duplicate_models_two_defaults_and_bad_prices() {
    let error = catalog(r#"[{ id = "a" }, { id = "a" }]"#, "")
        .unwrap_err()
        .to_string();
    says(&error, "agents.oc.models.1.id: duplicate model \"a\"");
    let error = catalog(
        r#"[{ id = "a", default = true }, { id = "b", default = true }]"#,
        "",
    )
    .unwrap_err()
    .to_string();
    says(&error, "at most one model can be the default");
    let error = catalog(r#"[{ id = "a", input_price = -1, price_ref = "x:y" }]"#, "")
        .unwrap_err()
        .to_string();
    says(&error, "agents.oc.models.0.input_price:");
    says(&error, "agents.oc.models.0.price_ref: must look like");
}

#[test]
fn fills_the_optional_sections() {
    let c = with(
        "",
        "[usage.ollama]\n[usage.claude]\nprobe = true\n[rankings.artificial_analysis]\n[notify]\ntelegram = { chat = \"1\" }\nntfy = { url = \"https://ntfy.example.com/t\" }\ncommand = [\"say\"]\n[archive]\nsummarizer = { agent = \"claude\" }\n",
    )
    .unwrap();
    assert_eq!(c.usage.ollama_key_env.as_deref(), Some("OLLAMA_API_KEY"));
    assert_eq!(c.usage.claude_probe, Some(true));
    assert_eq!(
        c.artificial_analysis_key_env.as_deref(),
        Some("ARTIFICIAL_ANALYSIS_API_KEY")
    );
    assert_eq!(c.notify.telegram.unwrap().token_env, "TELEGRAM_BOT_TOKEN");
    assert_eq!(c.notify.command.unwrap(), ["say"]);
    let archive = c.archive.unwrap();
    assert_eq!(archive.after, Duration::from_secs(35 * 86_400));
    assert_eq!(archive.dir, c.state_dir.join("archive"));
    assert_eq!(archive.max_per_run, 20);
    assert!(archive.agent_hint && !archive.delete_agent_transcripts);
}

#[test]
fn checks_that_names_point_at_something() {
    let error = refused(
        "",
        "[agents.b]\ndriver = \"fake\"\nworkspace = \"nope\"\n[archive]\nsummarizer = { agent = \"ghost\" }\n",
    );
    says(
        &error,
        "agents.b.workspace: unknown workspace \"nope\"; configured: app",
    );
    says(
        &error,
        "archive.summarizer.agent: unknown agent \"ghost\"; configured: claude, b",
    );
    let error = refused(
        "",
        "[agents.oc]\ndriver = \"fake\"\nmodels = [{ id = \"a\" }]\n[archive]\nsummarizer = { agent = \"oc\", model = \"z\" }",
    );
    says(&error, "agent \"oc\" has no model \"z\"; catalog: a");
}

#[test]
fn refuses_the_removed_settings_with_what_to_do_instead() {
    let error = refused(
        "",
        r#"
[agents.b]
driver = "claude"
run_as = "sam"
host = "homeserver"
[users."alex@example.com"]
agents = ["claude"]
[[peers]]
id = "mini"
[peer_server]
listen = "127.0.0.1:1"
[machine_clients.bot]
token_file = "/t"
user = "alex@example.com"
"#,
    );
    for line in [
        "agents.b.run_as: run_as is gone",
        "agents.b.host: host is gone",
        "users: [users] is gone",
        "peers: [[peers]] is gone",
        "peer_server: [peer_server] is gone",
        "machine_clients.bot.user: user is gone",
    ] {
        says(&error, line);
    }
    let error = parse(&MINIMAL.replace(
        "app = \"/srv/app\"",
        "app = { path = \"/srv/app\", host = \"homeserver\" }",
    ))
    .unwrap_err()
    .to_string();
    says(&error, "workspaces.app.host: host is gone");
}

#[test]
fn machine_clients_name_their_own_agents_and_workspaces() {
    let c = with(
        "",
        "[machine_clients.bot]\ntoken_file = \"~/token\"\nagents = [\"claude\", \"mini/claude\"]\nworkspaces = [\"app\"]\n",
    )
    .unwrap();
    let bot = &c.machine_clients["bot"];
    assert_eq!(bot.token_file, home_dir().join("token"));
    assert_eq!(bot.agents, ["claude", "mini/claude"]);
    let error = refused(
        "",
        "[machine_clients.bot]\ntoken_file = \"/t\"\nagents = [\"ghost\"]\n",
    );
    says(
        &error,
        "machine_clients.bot.agents: unknown agent \"ghost\"",
    );
    says(&error, "machine_clients.bot.workspaces:");
}

#[test]
fn refuses_a_slash_in_an_id() {
    let error =
        parse("[agents.\"mini/claude\"]\ndriver = \"claude\"\n[workspaces]\n\"a/b\" = \"/a\"\n")
            .unwrap_err()
            .to_string();
    says(&error, "agents.mini/claude: an id cannot contain \"/\"");
    says(&error, "workspaces.a/b: an id cannot contain \"/\"");
}

/// The web listener, which only a config that asks for it has.
const WEB: &str = "[http]\nenabled = true";

const ACCESS: &str = "[auth]\nlogin = \"cloudflare-access\"\nteam = \"t\"\naud = \"a\"\nallow = [\"alex@example.com\"]\n";

#[test]
fn only_cloudflare_access_may_listen_beyond_this_machine() {
    let open = "listen = \"0.0.0.0:8787\"";
    says(
        &refused(open, WEB),
        "only allowed when listening on loopback",
    );
    says(
        &refused(
            "listen = \"0.0.0.0:8787\"\npublic_url = \"https://switchboard.example.com\"",
            &format!("{WEB}\n[auth]\nlogin = \"dev\"\nemail = \"alex@example.com\""),
        ),
        "auth.login = \"dev\" is only allowed",
    );
    with(
        "listen = \"0.0.0.0:8787\"\npublic_url = \"https://switchboard.example.com\"",
        &format!("{WEB}\n{ACCESS}"),
    )
    .unwrap();
    with(open, "[http]\nenabled = false").unwrap();
    for local in ["localhost:8787", "[::1]:8787", "127.0.0.2:80"] {
        with(&format!("listen = \"{local}\""), WEB).unwrap();
    }
    says(
        &refused("listen = \"8787\"", ""),
        "listen must be host:port",
    );
}

#[test]
fn sign_in_needs_a_public_url() {
    says(
        &refused("", &format!("{WEB}\n{ACCESS}")),
        "public_url: public_url is required when auth.login = \"cloudflare-access\"",
    );
    says(
        &refused(
            "",
            &format!("{WEB}\n{}", ACCESS.replace("alex@example.com", "nope")),
        ),
        "auth.allow.0: Invalid email address",
    );
}

#[test]
fn unsaid_the_web_listener_is_on_only_with_cloudflare_access() {
    let public = "public_url = \"https://switchboard.example.com\"";
    assert!(with(public, ACCESS).unwrap().http_enabled);
    let off = format!("[http]\nenabled = false\n{ACCESS}");
    assert!(!with(public, &off).unwrap().http_enabled);
    let dev = "[auth]\nlogin = \"dev\"\nemail = \"alex@example.com\"";
    assert!(!with("", dev).unwrap().http_enabled);
    assert!(!with("", "[http]").unwrap().http_enabled);
    assert!(with("", WEB).unwrap().http_enabled);
}

#[test]
fn a_web_port_open_without_sign_in_is_warned_about() {
    use crate::control::checks::open_web_port;
    let on = "[http]\nenabled = true";
    assert!(
        open_web_port(&ok(MINIMAL)).is_none(),
        "off unless asked for"
    );
    let open = open_web_port(&with("", on).unwrap()).unwrap();
    assert!(
        open.contains("127.0.0.1:8787 is open without sign-in"),
        "{open}"
    );
    let dev = with(
        "public_url = \"http://localhost:8787\"",
        &format!("{on}\n[auth]\nlogin = \"dev\"\nemail = \"alex@example.com\""),
    );
    assert!(open_web_port(&dev.unwrap()).is_some());
    let signed = with(
        "public_url = \"https://switchboard.example.com\"",
        &format!("{on}\n{ACCESS}"),
    );
    assert!(open_web_port(&signed.unwrap()).is_none());
}

#[test]
fn a_shared_computer_never_gets_an_open_port_without_a_login() {
    says(
        &refused("", &format!("{WEB}\n[door]")),
        "every account on this computer",
    );
    let me = crate::net::account().unwrap().name;
    let door = with("", "[door]\n[http]\nenabled = false").unwrap().door;
    let socket = door.unwrap().socket;
    assert_eq!(socket, crate::door::engine_socket(&me));
}

#[test]
fn a_program_here_cannot_pass_for_one_on_another_machine() {
    let table = "[machine_clients.\"main/ci\"]\ntoken_file = \"/t\"\nagents = [\"claude\"]\nworkspaces = [\"app\"]";
    says(&refused("", table), "machine_clients.main/ci:");
}

#[test]
fn reads_owner_door_and_link() {
    let c = with(
        "owner = \"alex@example.com\"",
        "[http]\nenabled = false\n[door]\nsocket = \"/run/x.sock\"\n[link]\nname = \"mini\"\nlisten = \"127.0.0.1:9\"\naddress = \"mini.local\"\n",
    )
    .unwrap();
    assert_eq!(c.owner.as_deref(), Some("alex@example.com"));
    let door = c.door.unwrap();
    assert_eq!(door.socket, PathBuf::from("/run/x.sock"));
    assert_eq!(door.user, crate::door::DOOR_ACCOUNT);
    assert_eq!(c.link.name, "mini");
    assert_eq!(c.link.address.as_deref(), Some("mini.local"));
    says(&refused("", "[link]\nname = \"a/b\""), "link.name:");
}

/// The example with each commented table and key turned on.
fn everything_on(example: &str) -> String {
    let mut out = Vec::new();
    for line in example.lines() {
        let on = line.strip_prefix("# ").filter(|rest| {
            let key = rest.split_once('=').map(|(k, _)| k.trim());
            rest.starts_with('[') && rest.contains(']')
                || rest.starts_with("  {")
                || rest.starts_with(']')
                || key.is_some_and(|k| {
                    !k.is_empty()
                        && k.chars()
                            .all(|c| c.is_ascii_lowercase() || c == '_' || c == '.')
                })
        });
        out.push(on.unwrap_or(line));
    }
    out.join("\n")
}

#[test]
fn the_example_config_parses_as_shipped_and_with_everything_on() {
    let example = include_str!("../../../../switchboard.example.toml");
    ok(example);
    let all = everything_on(example);
    let c = parse(&all).unwrap_or_else(|e| panic!("{e}\n{all}"));
    assert_eq!(c.agents.len(), 2);
    assert!(!c.agents[1].models.is_empty());
    assert!(c.owner.is_some() && c.door.is_some() && c.archive.is_some());
    assert!(c.notify.telegram.is_some() && c.notify.ntfy_url.is_some());
    assert!(c.link.address.is_some() && !c.machine_clients.is_empty());
    assert!(matches!(c.auth, Auth::CloudflareAccess { .. }));
    assert!(c.usage.ollama_key_env.is_some() && c.artificial_analysis_key_env.is_some());
}

#[test]
fn an_address_others_can_reach_needs_a_real_login() {
    let dev = "[http]\nenabled = true\n[auth]\nlogin = \"dev\"\nemail = \"alex@example.com\"";
    let at = |url: &str| with(&format!("public_url = \"{url}\""), dev);
    for url in [
        "http://127.0.0.1:8787",
        "http://localhost:8787",
        "http://[::1]:8787",
    ] {
        at(url).unwrap();
    }
    for url in [
        "https://switchboard.example.com",
        "http://192.168.1.20:8787",
        "http://localhost.example.com",
    ] {
        let error = at(url).unwrap_err().to_string();
        assert!(error.contains("lets in everyone"), "{url}: {error}");
        says(
            &refused(&format!("public_url = \"{url}\""), WEB),
            "lets in everyone",
        );
    }
}

#[test]
fn a_config_others_can_change_is_not_used() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.toml");
    std::fs::write(&file, "owner = \"alex@example.com\"\n").unwrap();
    for bits in [0o666, 0o646] {
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(bits)).unwrap();
        let error = format!("{:#}", load(&file).unwrap_err());
        assert!(error.contains("chmod go-w"), "{error}");
    }
}
