//! What is on this computer: folders to suggest, and paths as a person types them.

use std::path::{Path, PathBuf};

const ROOTS: [&str; 7] = [
    "src", "dev", "code", "projects", "Projects", "repos", "work",
];
const SCAN_CAP: usize = 400;
const FOUND_CAP: usize = 40;

fn folders(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut all: Vec<PathBuf> = entries
        .take(SCAN_CAP)
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .collect();
    all.sort();
    all
}

/// Git repositories one or two levels under the usual places. A linked worktree has a `.git` file, not a
/// folder, and is left out.
pub fn repositories(home: &Path) -> Vec<PathBuf> {
    let is_repo = |dir: &Path| dir.join(".git").is_dir();
    let mut found: Vec<PathBuf> = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    for root in ROOTS {
        let root = home.join(root);
        // On a Mac `projects` and `Projects` are one folder.
        let Ok(real) = root.canonicalize() else {
            continue;
        };
        if seen.contains(&real) {
            continue;
        }
        seen.push(real);
        for dir in folders(&root) {
            if is_repo(&dir) {
                found.push(dir);
            } else {
                found.extend(folders(&dir).into_iter().filter(|d| is_repo(d)));
            }
            if found.len() >= FOUND_CAP {
                found.truncate(FOUND_CAP);
                return found;
            }
        }
    }
    found
}

/// `~`, `~/x` and paths relative to `cwd`, made absolute.
pub fn expand(typed: &str, home: &Path, cwd: &Path) -> PathBuf {
    let path = match typed.strip_prefix('~') {
        Some("") => home.to_owned(),
        Some(rest) if rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
        _ => cwd.join(typed),
    };
    path.components().collect()
}

pub fn tilde(path: &Path, home: &Path) -> String {
    let text = match path.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    };
    super::widgets::clean(&text)
}

/// The folders that complete `typed`, written the way it was typed.
pub fn complete(typed: &str, home: &Path, cwd: &Path) -> Vec<String> {
    if typed == "~" {
        return vec!["~/".into()];
    }
    let (head, start) = typed
        .rfind('/')
        .map_or(("", typed), |at| typed.split_at(at + 1));
    let dir = if head.is_empty() {
        cwd.to_owned()
    } else {
        expand(head, home, cwd)
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<String> = entries
        .take(SCAN_CAP)
        .filter_map(Result::ok)
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with(start) && (start.starts_with('.') || !n.starts_with('.')))
        .map(|n| format!("{head}{n}/"))
        .collect();
    found.sort();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_repositories_shallowly_under_the_usual_places() {
        let home = tempfile::tempdir().unwrap();
        let make = |p: &str| std::fs::create_dir_all(home.path().join(p)).unwrap();
        make("code/app/.git");
        make("code/group/api/.git");
        make("code/group/deeper/no/.git");
        make("code/plain");
        make("elsewhere/other/.git");
        make("code/linked");
        std::fs::write(home.path().join("code/linked/.git"), "gitdir: x").unwrap();
        let found = repositories(home.path());
        assert_eq!(
            found,
            [
                home.path().join("code/app"),
                home.path().join("code/group/api")
            ]
        );
    }

    #[test]
    fn typed_paths_take_a_tilde_and_complete() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("code/app")).unwrap();
        std::fs::create_dir_all(home.path().join("code/.hidden")).unwrap();
        std::fs::write(home.path().join("code/afile"), "").unwrap();
        let cwd = home.path().join("code");
        assert_eq!(expand("~/code/", home.path(), &cwd), cwd);
        assert_eq!(expand("app", home.path(), &cwd), cwd.join("app"));
        assert_eq!(complete("~/co", home.path(), &cwd), ["~/code/"]);
        assert_eq!(complete("~/code/", home.path(), &cwd), ["~/code/app/"]);
        assert_eq!(complete("a", home.path(), &cwd), ["app/"]);
        assert_eq!(tilde(&cwd, home.path()), "~/code");
    }
}
