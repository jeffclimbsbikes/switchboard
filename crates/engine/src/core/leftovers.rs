//! Agents that outlived the engine that started them. They are recognised by pid and start time, because
//! a pid alone may belong to someone else by now.

use std::io;
use std::process::Stdio;
use std::time::Duration;

use jiff::Timestamp;
use rustix::process::{Pid, Signal, kill_process};
use tokio::process::Command;
use tokio::time::{Instant, sleep};

/// An agent process as it was launched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProcess {
    pub session: String,
    pub pid: u32,
    /// The engine that launched it.
    pub server: u32,
    pub started_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Running {
    pid: u32,
    ppid: u32,
    started_ms: i64,
}

const START_TOLERANCE_MS: u64 = 5_000;
const GRACE: Duration = Duration::from_secs(3);
const KILL_WAIT: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(50);

/// `[[days-]hours:]minutes:seconds`.
fn elapsed_ms(etime: &str) -> Option<i64> {
    let (days, clock) = etime.split_once('-').unwrap_or(("0", etime));
    let seconds = clock
        .split(':')
        .try_fold(0i64, |sum, part| Some(sum * 60 + part.parse::<i64>().ok()?))?;
    Some((days.parse::<i64>().ok()? * 86_400 + seconds) * 1000)
}

fn parse(listing: &str, now_ms: i64) -> Vec<Running> {
    listing
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some(Running {
                pid: fields.next()?.parse().ok()?,
                ppid: fields.next()?.parse().ok()?,
                started_ms: now_ms - elapsed_ms(fields.next()?)?,
            })
        })
        .collect()
}

async fn running() -> io::Result<Vec<Running>> {
    let output = Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,etime="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await?;
    if !output.status.success() {
        return Err(io::Error::other("ps failed"));
    }
    let now = Timestamp::now().as_millisecond();
    Ok(parse(&String::from_utf8_lossy(&output.stdout), now))
}

fn same(a: &Running, b: &Running) -> bool {
    a.pid == b.pid && a.started_ms.abs_diff(b.started_ms) <= START_TOLERANCE_MS
}

fn find<'a>(agent: &AgentProcess, all: &'a [Running]) -> Option<&'a Running> {
    let launched = Running {
        pid: agent.pid,
        ppid: 0,
        started_ms: agent.started_at.parse::<Timestamp>().ok()?.as_millisecond(),
    };
    all.iter().find(|p| same(p, &launched))
}

/// An agent need not be its server's child: a wrapper can stand between them.
fn descends(from: &Running, ancestor: u32, all: &[Running]) -> bool {
    let mut at = from;
    // A listing is not taken in one instant, so its parents could go in a circle.
    for _ in 0..all.len() {
        if at.ppid == ancestor {
            return true;
        }
        let Some(parent) = all.iter().find(|p| p.pid == at.ppid && p.pid > 1) else {
            return false;
        };
        at = parent;
    }
    false
}

fn tree(root: Running, all: &[Running]) -> Vec<Running> {
    let mut found = vec![root];
    let mut next = 0;
    while let Some(parent) = found.get(next).copied() {
        next += 1;
        for child in all.iter().filter(|p| p.ppid == parent.pid) {
            if !found.contains(child) {
                found.push(*child);
            }
        }
    }
    found
}

fn signal(pid: u32, signal: Signal) {
    // 0 would be this whole process group, 1 is init.
    if let Some(pid) = i32::try_from(pid)
        .ok()
        .filter(|p| *p > 1)
        .and_then(Pid::from_raw)
    {
        let _ = kill_process(pid, signal);
    }
}

/// The agents whose engine is still running and looks after them, such as another `stdio` on the same state.
pub async fn attended(launched: &[AgentProcess]) -> io::Result<Vec<AgentProcess>> {
    let others: Vec<&AgentProcess> = launched
        .iter()
        .filter(|agent| agent.server != std::process::id())
        .collect();
    if others.is_empty() {
        return Ok(Vec::new());
    }
    let all = running().await?;
    Ok(others
        .into_iter()
        .filter(|agent| find(agent, &all).is_some_and(|p| descends(p, agent.server, &all)))
        .cloned()
        .collect())
}

/// Those of `processes` still running after at most `limit`.
async fn survivors(processes: &[Running], limit: Duration) -> io::Result<Vec<Running>> {
    let deadline = Instant::now() + limit;
    loop {
        let now = running().await?;
        let left: Vec<Running> = processes
            .iter()
            .filter(|p| now.iter().any(|q| same(p, q)))
            .copied()
            .collect();
        if left.is_empty() || Instant::now() >= deadline {
            return Ok(left);
        }
        sleep(POLL).await;
    }
}

/// Ends agents that outlived their engine, with everything they started. This engine is spared when it was
/// itself started from such an agent. Returns the agents that could not be ended, such as another user's.
pub async fn end_leftovers(launched: &[AgentProcess]) -> io::Result<Vec<AgentProcess>> {
    if launched.is_empty() {
        return Ok(Vec::new());
    }
    let listed = running().await?;
    let others: Vec<Running> = listed
        .iter()
        .filter(|p| p.pid != std::process::id())
        .copied()
        .collect();
    let orphans: Vec<(&AgentProcess, Vec<Running>)> = launched
        .iter()
        .filter_map(|agent| {
            let root = find(agent, &others)?;
            (!descends(root, agent.server, &listed)).then(|| (agent, tree(*root, &others)))
        })
        .collect();
    if orphans.is_empty() {
        return Ok(Vec::new());
    }
    let everything: Vec<Running> = orphans.iter().flat_map(|(_, tree)| tree.clone()).collect();
    for (agent, _) in &orphans {
        signal(agent.pid, Signal::TERM);
    }
    for process in survivors(&everything, GRACE).await? {
        signal(process.pid, Signal::KILL);
    }
    let left = survivors(&everything, KILL_WAIT).await?;
    Ok(orphans
        .into_iter()
        .filter(|(_, tree)| tree.iter().any(|p| left.contains(p)))
        .map(|(agent, _)| agent.clone())
        .collect())
}

#[cfg(test)]
pub mod testing {
    use std::process::Stdio;

    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::process::{Child, Command};

    use super::*;

    pub fn alive(pid: u32) -> bool {
        rustix::process::test_kill_process(Pid::from_raw(pid as i32).unwrap()).is_ok()
    }

    pub fn launched(session: &str, pid: u32, server: u32) -> AgentProcess {
        AgentProcess {
            session: session.into(),
            pid,
            server,
            started_at: crate::time::now(),
        }
    }

    /// No process has this pid: it is above every system's limit.
    pub const GONE: u32 = 99_999_999;

    /// Kills what a test started, however the test ends.
    pub struct Kill(pub Vec<u32>);

    impl Drop for Kill {
        fn drop(&mut self) {
            for pid in &self.0 {
                signal(*pid, Signal::KILL);
            }
        }
    }

    /// Runs `script` and returns the pids on its first line.
    pub async fn shell(script: &str) -> (Child, Vec<u32>) {
        let mut child = Command::new("sh")
            .args(["-c", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .await
            .unwrap();
        let pids = line
            .split_whitespace()
            .map(|pid| pid.parse().unwrap())
            .collect();
        (child, pids)
    }

    /// An agent that ignores SIGTERM, and the command it runs. Its engine has gone.
    pub async fn orphan() -> Kill {
        let (mut server, pids) = shell(
            r#"sh -c 'trap "" TERM; sleep 60 >/dev/null 2>&1 & echo $$ $!; exec >/dev/null 2>&1; while :; do sleep 1; done' &"#,
        )
        .await;
        server.wait().await.unwrap();
        Kill(pids)
    }

    /// An agent behind a wrapper, and the engine that still looks after it.
    pub async fn attended_agent() -> (Child, Kill, u32) {
        let (server, pids) = shell("sh -c 'sleep 60 >/dev/null 2>&1 & echo $!; wait'; :").await;
        let pid = server.id().unwrap();
        (server, Kill(pids), pid)
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    #[test]
    fn reads_every_form_of_elapsed_time() {
        assert_eq!(elapsed_ms("00:07"), Some(7_000));
        assert_eq!(elapsed_ms("01:02:03"), Some(3_723_000));
        assert_eq!(elapsed_ms("2-00:00:01"), Some(172_801_000));
        assert_eq!(elapsed_ms("?"), None);
    }

    #[tokio::test]
    async fn ends_an_orphan_and_what_it_runs_even_when_it_ignores_sigterm() {
        let orphan = orphan().await;
        assert!(orphan.0.iter().all(|pid| alive(*pid)));
        let left = end_leftovers(&[launched("otter", orphan.0[0], GONE)]).await;
        assert_eq!(left.unwrap(), []);
        assert!(!orphan.0.iter().any(|pid| alive(*pid)));
    }

    #[tokio::test]
    async fn leaves_an_agent_whose_engine_still_runs() {
        let (_server, agent, server) = attended_agent().await;
        let agent_of = launched("otter", agent.0[0], server);
        assert_eq!(
            end_leftovers(std::slice::from_ref(&agent_of))
                .await
                .unwrap(),
            []
        );
        assert!(alive(agent.0[0]));
        assert_eq!(
            attended(std::slice::from_ref(&agent_of)).await.unwrap(),
            [agent_of]
        );
        let orphaned = launched("otter", agent.0[0], GONE);
        assert_eq!(attended(&[orphaned]).await.unwrap(), []);
    }

    #[tokio::test]
    async fn leaves_another_process_that_got_the_pid_later() {
        let orphan = orphan().await;
        let mut agent = launched("otter", orphan.0[0], GONE);
        agent.started_at = "2026-01-01T00:00:00.000Z".into();
        assert_eq!(end_leftovers(&[agent]).await.unwrap(), []);
        assert!(alive(orphan.0[0]));
    }

    const INSIDE: &str = "SWITCHBOARD_TEST_INSIDE_AN_AGENT";

    #[tokio::test]
    async fn spares_an_engine_started_from_inside_such_an_agent() {
        if std::env::var_os(INSIDE).is_some() {
            let agent = std::os::unix::process::parent_id();
            let _ = end_leftovers(&[launched("otter", agent, GONE)]).await;
            println!("still here");
            return;
        }
        let output = Command::new("sh")
            .args(["-c", r#"trap "" TERM; "$0" --exact "$1" --nocapture; :"#])
            .arg(std::env::current_exe().unwrap())
            .arg("core::leftovers::tests::spares_an_engine_started_from_inside_such_an_agent")
            .env(INSIDE, "1")
            .output()
            .await
            .unwrap();
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(said.contains("still here"), "{said}");
    }
}
