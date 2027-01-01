use std::os::unix::fs::{PermissionsExt, symlink};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use tokio::task::JoinHandle;

use super::*;
use crate::testing::script;

const EVERY: Duration = Duration::from_millis(20);
const WAIT: Duration = Duration::from_secs(20);

/// A program that runs: it answers the two questions and writes down that it was asked.
const RUNS: &str =
    "echo \"$1\" >> \"$0.asked\"\n[ \"$1\" = --version ] && echo 0.1.0 || echo 'auth: none'";

struct Watched {
    dir: tempfile::TempDir,
    quiet: Arc<AtomicBool>,
    /// How often it was asked whether anything runs, which is only once a new program is known to run.
    asked: Arc<AtomicUsize>,
    done: JoinHandle<()>,
}

impl Watched {
    /// Watches `<dir>/program`, which `place` puts there.
    fn new(quiet: bool, every: Duration, place: impl FnOnce(&Path)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        place(dir.path());
        let program = Program::at(dir.path().join("program"), Path::new("/c.toml")).unwrap();
        let quiet = Arc::new(AtomicBool::new(quiet));
        let asked = Arc::new(AtomicUsize::new(0));
        let (is_quiet, count) = (quiet.clone(), asked.clone());
        let done = tokio::spawn(async move {
            let look = || {
                count.fetch_add(1, Ordering::SeqCst);
                is_quiet.load(Ordering::SeqCst)
            };
            program.replaced(every, look).await;
        });
        Self {
            dir,
            quiet,
            asked,
            done,
        }
    }

    fn running(quiet: bool) -> Self {
        Self::new(quiet, EVERY, |dir| drop(script(dir, "program", RUNS)))
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("program")
    }

    /// Puts a program in place the way most updates do: written beside it, then renamed over it.
    fn rename_over(&self, body: &str) {
        let new = script(self.dir.path(), "new", body);
        std::fs::rename(new, self.path()).unwrap();
    }

    fn questions(&self) -> usize {
        let asked = std::fs::read_to_string(self.dir.path().join("program.asked"));
        asked.unwrap_or_default().lines().count()
    }

    async fn until(&self, what: &str, done: impl Fn() -> bool) {
        let wait = async {
            while !done() {
                tokio::time::sleep(EVERY / 4).await;
            }
        };
        tokio::time::timeout(WAIT, wait).await.expect(what);
    }

    async fn says_so(self) {
        let done = tokio::time::timeout(WAIT, self.done).await;
        done.expect("the update is noticed").unwrap();
    }

    async fn says_nothing(&self) {
        tokio::time::sleep(EVERY * 25).await;
        assert!(!self.done.is_finished());
    }
}

#[tokio::test]
async fn a_program_put_in_its_place_is_noticed_even_with_the_same_version_size_and_time() {
    let watched = Watched::running(true);
    let old = std::fs::metadata(watched.path()).unwrap();
    let new = script(watched.dir.path(), "new", RUNS);
    let file = std::fs::File::options().append(true).open(&new).unwrap();
    file.set_modified(old.modified().unwrap()).unwrap();
    drop(file);
    std::fs::rename(new, watched.path()).unwrap();
    let new = std::fs::metadata(watched.path()).unwrap();
    assert_eq!((new.mtime(), new.size()), (old.mtime(), old.size()));
    watched.says_so().await;
}

#[tokio::test]
async fn a_link_that_points_elsewhere_is_noticed() {
    let watched = Watched::new(true, EVERY, |dir| {
        for version in ["1", "2"] {
            std::fs::create_dir(dir.join(version)).unwrap();
            script(&dir.join(version), "switchboard", RUNS);
        }
        symlink("1", dir.join("current")).unwrap();
        symlink("current/switchboard", dir.join("program")).unwrap();
    });
    watched.says_nothing().await;
    let dir = watched.dir.path();
    symlink("2", dir.join("next")).unwrap();
    std::fs::rename(dir.join("next"), dir.join("current")).unwrap();
    watched.says_so().await;
}

#[tokio::test]
async fn nothing_happens_while_it_is_missing_or_back_as_it_was_or_only_touched() {
    let watched = Watched::running(true);
    let aside = watched.dir.path().join("aside");
    std::fs::rename(watched.path(), &aside).unwrap();
    watched.says_nothing().await;
    std::fs::rename(&aside, watched.path()).unwrap();
    std::fs::set_permissions(watched.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    watched.says_nothing().await;
    assert_eq!(watched.questions(), 0);

    std::fs::remove_file(watched.path()).unwrap();
    watched.says_nothing().await;
    script(watched.dir.path(), "program", RUNS);
    watched.says_so().await;
}

#[tokio::test]
async fn one_that_is_still_being_written_is_left_alone() {
    let every = Duration::from_millis(400);
    let watched = Watched::new(true, every, |dir| drop(script(dir, "program", RUNS)));
    std::fs::remove_file(watched.path()).unwrap();
    // It would run already; what counts is that it keeps changing.
    script(watched.dir.path(), "program", RUNS);
    for n in 0..200 {
        let text = format!("#!/bin/sh\n{RUNS}\n{}", "#\n".repeat(n));
        std::fs::write(watched.path(), text).unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(watched.questions(), 0);
    assert!(!watched.done.is_finished());
    watched.says_so().await;
}

#[tokio::test]
async fn one_that_does_not_run_never_leads_to_a_restart_and_a_later_good_one_does() {
    for broken in [
        "echo \"$1\" >> \"$0.asked\"; exit 1",
        "echo \"$1\" >> \"$0.asked\"",
        "echo \"$1\" >> \"$0.asked\"; kill -9 $$",
        "echo \"$1\" >> \"$0.asked\"; [ \"$1\" = --version ] && echo 0.2.0 && exit 1; echo 'auth: none'",
        "echo \"$1\" >> \"$0.asked\"; [ \"$1\" = --version ] || echo 'auth: none'",
        // A program that runs and refuses the config: nothing on stdout.
        "echo \"$1\" >> \"$0.asked\"\n[ \"$1\" = --version ] && echo 0.2.0 || { echo no >&2; exit 1; }",
    ] {
        let watched = Watched::running(true);
        watched.rename_over(broken);
        // It is tried again, since the reason may pass, but not at every look.
        watched
            .until("a first try", || watched.questions() >= 1)
            .await;
        let first = std::time::Instant::now();
        watched
            .until("a second try", || watched.questions() >= 3)
            .await;
        assert!(first.elapsed() >= EVERY * 9, "{broken}");
        assert!(!watched.done.is_finished(), "{broken}");
        assert_eq!(watched.asked.load(Ordering::SeqCst), 0, "{broken}");
        watched.rename_over(RUNS);
        watched.says_so().await;
    }
}

#[tokio::test]
async fn a_file_that_is_no_program_never_leads_to_a_restart() {
    for content in [
        &b""[..],
        b"\x7fELF\x02\x01\x01 cut off",
        b"\xcf\xfa\xed\xfe cut off",
    ] {
        let watched = Watched::running(true);
        let new = watched.dir.path().join("new");
        std::fs::write(&new, content).unwrap();
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(&new, watched.path()).unwrap();
        watched.says_nothing().await;
        assert_eq!(watched.asked.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn a_linux_program_cut_off_by_one_byte_is_not_whole() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("program");
    // 300 bytes: the header, something, and 2 sections of 64 bytes from 172 on.
    let mut program = vec![0u8; 300];
    program[..6].copy_from_slice(b"\x7fELF\x02\x01");
    program[0x28] = 172;
    program[0x3a] = 64;
    program[0x3c] = 2;
    std::fs::write(&path, &program).unwrap();
    assert!(is_whole(&path).unwrap());
    std::fs::write(&path, &program[..299]).unwrap();
    assert!(!is_whole(&path).unwrap());
    std::fs::write(&path, "#!/bin/sh\n").unwrap();
    assert!(is_whole(&path).unwrap());
}

#[tokio::test]
async fn it_waits_for_as_long_as_something_runs_and_for_two_quiet_looks_in_a_row() {
    let watched = Watched::running(false);
    watched.rename_over(RUNS);
    let looks = || watched.asked.load(Ordering::SeqCst);
    watched.until("many looks", || looks() >= 20).await;
    assert!(!watched.done.is_finished());
    assert_eq!(watched.questions(), 2, "a program that runs is tried once");
    let before = looks();
    watched.quiet.store(true, Ordering::SeqCst);
    watched
        .until("the end", || watched.done.is_finished())
        .await;
    assert!(looks() >= before + 2);
}
