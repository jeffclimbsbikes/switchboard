//! The arguments `claude` is started with.

use crate::protocol::Start;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_follow_the_options() {
        let start = |permission_mode: &str| Start {
            permission_mode: permission_mode.into(),
            ..Start::default()
        };
        let plain = claude_args(&start("default"));
        assert_eq!(plain.last().unwrap(), "--permission-mode=default");
        let full = claude_args(&Start {
            model: Some("haiku".into()),
            resume: Some("abc".into()),
            ..start("bypassPermissions")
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
}
