//! Stands in for `claude auth status` and `claude auth login`, keeping the login in `CLAUDE_CONFIG_DIR`.

use std::io::{BufRead, Write};
use std::path::PathBuf;

use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};

fn say(text: &str) {
    let mut out = std::io::stdout().lock();
    if write!(out, "{text}").and_then(|()| out.flush()).is_err() {
        std::process::exit(1);
    }
}

fn main() {
    let dir = PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").expect("CLAUDE_CONFIG_DIR"));
    std::fs::create_dir_all(&dir).expect("config dir");
    let creds = dir.join("login.json");
    let args: Vec<String> = std::env::args().skip(1).collect();
    let word = |i: usize| args.get(i).map(String::as_str);
    match (word(0), word(1)) {
        (Some("auth"), Some("status")) => {
            if let Ok(saved) = std::fs::read_to_string(&creds) {
                let saved: Value = serde_json::from_str(&saved).expect("login.json");
                let status = json!({
                    "loggedIn": true,
                    "loginExpiresAt": saved["expiresAt"],
                    "subscriptionType": "max",
                    "email": "secret@example.com",
                });
                say(&format!("{status}\n"));
            } else {
                let status =
                    json!({"loggedIn": false, "authMethod": "none", "loginExpiresAt": null});
                say(&format!("{status}\n"));
                std::process::exit(1);
            }
        }
        (Some("auth"), Some("login")) => {
            std::fs::write(dir.join("login.pid"), std::process::id().to_string()).expect("pid");
            say("Opening browser to sign in…\n");
            say(
                "If the browser didn't open, visit: https://claude.com/cai/oauth/authorize?code=true&client_id=fake&state=abc\n",
            );
            say("Paste code here if prompted > ");
            let Some(Ok(line)) = std::io::stdin().lock().lines().next() else {
                std::process::exit(1);
            };
            if line.trim() != "good-code#abc" {
                say(&format!("\nCouldn't log in: bad code {line}\n"));
                std::process::exit(1);
            }
            let in_30_days = Timestamp::now() + SignedDuration::from_hours(30 * 24);
            let saved = json!({
                "expiresAt": in_30_days.to_string(),
                "accessToken": "sk-ant-oat01-SECRET",
            });
            std::fs::write(&creds, saved.to_string()).expect("login.json");
            say("\nLogin successful.\n");
        }
        _ => std::process::exit(2),
    }
}
