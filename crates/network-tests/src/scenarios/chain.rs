//! Switchboards in a row, each controlling the next one: `laptop` → `homeserver` → `workstation` → `studio`.

use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail, ensure};
use base64::Engine as _;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, Lines};
use tokio::process::{Child, ChildStdout};

use super::life::{exactly_once, row, segment, slow_on, unreachable};
use super::{Lab, Notes, basics, config, hasty, link, open_code, pair, until, upstream, url};
use crate::lab::{Account, Machine, Mcp};

const FOUR: [&str; 4] = ["laptop", "homeserver", "workstation", "studio"];
const STUDIO: &str = "homeserver/workstation/studio";
const SOON: Duration = Duration::from_secs(20);
/// A link that went silent is noticed after 40 s.
const SILENCE: Duration = Duration::from_secs(70);

struct Person {
    user: &'static str,
    /// What the agent is called, so that two people's are told apart.
    agent: &'static str,
    mcp: u16,
    link: u16,
}

const ALEX: Person = Person {
    user: "alex",
    agent: "claude",
    mcp: 8787,
    link: 8788,
};
const SAM: Person = Person {
    user: "sam",
    agent: "helper",
    mcp: 8790,
    link: 8789,
};

impl Person {
    fn email(&self) -> String {
        format!("{}@example.com", self.user)
    }

    /// An engine that writes every notification as one line of `~/told`. All have an `[archive]` but
    /// workstation: one in the middle without it must not hide the history below it.
    async fn start(&self, lab: &Lab, name: &str) -> Result<Account> {
        let account = lab.on(name, self.user).await?;
        let top = format!("owner = \"{}\"", self.email());
        let archive = match name {
            "workstation" => String::new(),
            _ => format!(
                "[archive]\nagent_hint = false\n\n[archive.summarizer]\nagent = \"{}\"\n\n",
                self.agent
            ),
        };
        let tables = format!(
            "{archive}[notify]\ncommand = [\"bash\", \"-c\", 'printf \"%s\\n\" \"$(cat)\" >>~/told']\n\n{}",
            link(name, self.link)
        );
        let config = hasty(config(self.mcp, &top, &tables))
            .replace("[agents.claude]", &format!("[agents.{}]", self.agent));
        account.configure(&config).await?;
        account.start().await?;
        Ok(account)
    }

    async fn front(&self, account: &Account) -> Result<Mcp> {
        account.mcp(&url(self.mcp), None).await
    }

    /// The line that says who comes in with a yes: everyone above, nearest first.
    fn consent(&self, above: &[&str]) -> String {
        let Some((asking, higher)) = above.split_first() else {
            return String::new();
        };
        if higher.is_empty() {
            return format!(
                "{asking} will control this machine, and so can whoever controls {asking}, now or later."
            );
        }
        format!(
            "{asking} will control this machine, and so will whoever controls {asking}: {}.",
            self.signed(higher)
        )
    }

    fn signed(&self, names: &[&str]) -> String {
        let all: Vec<String> = names
            .iter()
            .map(|n| format!("{n} ({})", self.email()))
            .collect();
        all.join(", ")
    }

    /// `names[0]` controls `names[1]`, and so on. Paired from the top down, so that everything below
    /// reaches the top only by being passed on.
    async fn row(&self, lab: &Lab, names: &[&str]) -> Result<Vec<Account>> {
        let mut at: Vec<Account> = Vec::new();
        for (i, name) in names.iter().enumerate() {
            at.push(self.start(lab, name).await?);
            if i > 0 {
                self.pair(&at[i - 1], &at[i], &names[..=i]).await?;
            }
        }
        Ok(at)
    }

    /// Pairs the last two of `names`, whose first ones are above already.
    async fn pair(&self, main: &Account, machine: &Account, names: &[&str]) -> Result<()> {
        let (name, above) = names.split_last().context("nobody to pair")?;
        let above: Vec<&str> = above.iter().rev().copied().collect();
        if above.len() > 1 {
            sits_under(main, &above[1..]).await?;
        }
        let shown = pair(main, machine, &format!("{name}:{}", self.link)).await?;
        let expected = self.consent(&above);
        ensure!(
            shown.lines().any(|l| l == expected),
            "{} was asked without `{expected}`: {shown}",
            machine.label
        );
        sits_under(machine, &above).await
    }
}

/// Waits until the machine knows exactly these above it, nearest first.
async fn sits_under(machine: &Account, above: &[&str]) -> Result<()> {
    until(
        &format!("{} to be under {above:?}", machine.label),
        SOON,
        async || {
            let state = upstream(machine).await?;
            let it = &state["upstream"];
            let higher = it["above"].as_array();
            let higher = higher.with_context(|| format!("it says {state}"))?;
            let mut names = vec![it["name"].as_str().unwrap_or_default()];
            names.extend(higher.iter().filter_map(|a| a["name"].as_str()));
            ensure!(names == above, "it says {names:?}");
            Ok(Some(()))
        },
    )
    .await
}

fn paths(names: &[&str], agent: &str) -> Vec<String> {
    let path = |n: usize| [&names[..n], &[agent]].concat().join("/");
    (0..=names.len()).map(path).collect()
}

async fn agents(mcp: &mut Mcp) -> Result<Vec<String>> {
    let answer = mcp.call("agents", json!({})).await?;
    let ids = answer["agents"].as_array().into_iter().flatten();
    Ok(ids
        .filter_map(|a| a["id"].as_str().map(str::to_owned))
        .collect())
}

async fn offers(mcp: &mut Mcp, expected: &[String]) -> Result<()> {
    until(
        &format!("the agents to be {expected:?}"),
        SOON,
        async || {
            let ids = agents(mcp).await?;
            ensure!(ids == expected, "they are {ids:?}");
            Ok(Some(()))
        },
    )
    .await
}

/// Waits until the session is idle with a reply that has `text` in it.
async fn says(mcp: &mut Mcp, session: &str, text: &str) -> Result<()> {
    until(&format!("{session} to say {text}"), SOON, async || {
        let it = mcp.wait_for(session, "idle", SOON).await?;
        let reply = it["reply"].as_str().unwrap_or_default();
        ensure!(reply.contains(text), "it says {it}");
        Ok(Some(()))
    })
    .await
}

async fn send(mcp: &mut Mcp, session: &str, message: &str) -> Result<()> {
    mcp.call("send", json!({ "session": session, "message": message }))
        .await
        .map(drop)
}

/// The names history gives for `query`.
async fn found(mcp: &mut Mcp, query: &str) -> Result<Vec<String>> {
    let answer = mcp.call("history", json!({ "query": query })).await?;
    let entries = answer["entries"]
        .as_array()
        .with_context(|| format!("no entries in {answer}"))?;
    Ok(entries
        .iter()
        .filter_map(|e| e["session"].as_str().map(str::to_owned))
        .collect())
}

/// How often the agent was given a prompt with `mark` in it, as its own engine tells it.
async fn prompts(account: &Account, session: &str, mark: &str) -> Result<usize> {
    let detail = account
        .control(&format!("/v1/sessions/{}?limit=1000", segment(session)))
        .await?;
    let events = detail["events"]
        .as_array()
        .with_context(|| format!("no events: {detail}"))?;
    Ok(events
        .iter()
        .filter(|e| e["event"]["type"] == "prompt" && e.to_string().contains(mark))
        .count())
}

fn last(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

// ---- one chain, from end to end

pub async fn chain(lab: Lab) -> Result<Notes> {
    let at = ALEX.row(&lab, &FOUR).await?;
    only_neighbours(&lab).await?;
    let mut fronts = Vec::new();
    for account in &at {
        fronts.push(ALEX.front(account).await?);
    }
    tree(&at, &mut fronts).await?;
    far_end(&at, &mut fronts[0]).await?;
    side_by_side(&at, &mut fronts).await?;
    let gone = leave(&at, &mut fronts[0]).await?;
    Ok(vec![
        "each machine reaches only its neighbours; the top runs, answers, stops and finds work on the last one".into(),
        "all four used at once: each sees itself and what is below it, and above it only names".into(),
        format!("the last one leaves: gone at the top after {gone:.1?}, the rest stays"),
    ])
}

/// Tries every address of every machine from every machine.
async fn only_neighbours(lab: &Lab) -> Result<()> {
    let mut machines = Vec::new();
    for name in FOUR {
        let machine = lab.machine(name).await?;
        machine
            .account("alex")
            .ok("nohup socat TCP-LISTEN:7000,reuseaddr,fork SYSTEM:'echo hello' >/dev/null 2>&1 </dev/null &")
            .await?;
        let addresses = machine.addresses().await?;
        machines.push((name, machine, addresses));
    }
    for (name, machine, own) in &machines {
        let (mut near, mut all) = (Vec::new(), Vec::new());
        for (other, _, addresses) in &machines {
            for (network, address) in addresses.iter().filter(|_| other != name) {
                all.push(address.as_str());
                if own.iter().any(|(n, _)| n == network) {
                    near.push(address.as_str());
                }
            }
        }
        let links = if *name == "laptop" || *name == "studio" {
            1
        } else {
            2
        };
        ensure!(
            near.len() == links && all.len() > links,
            "{name} is on the wrong networks: {own:?}"
        );
        near.sort_unstable();
        let script = format!(
            "for a in {}; do (timeout 2 bash -c \"</dev/tcp/$a/7000\" 2>/dev/null && echo $a) & done; wait",
            all.join(" ")
        );
        until(
            &format!("{name} to reach its neighbours"),
            SOON,
            async || {
                let out = machine.account("alex").sh(&script).await?.stdout;
                let mut reached: Vec<&str> = out.lines().collect();
                reached.sort_unstable();
                let beyond: Vec<_> = reached.iter().filter(|a| !near.contains(a)).collect();
                ensure!(
                    beyond.is_empty(),
                    "{name} reaches {beyond:?} beyond its neighbours"
                );
                Ok((reached == near).then_some(()))
            },
        )
        .await?;
    }
    Ok(())
}

async fn tree(at: &[Account], fronts: &mut [Mcp]) -> Result<()> {
    for (i, mcp) in fronts.iter_mut().enumerate() {
        offers(mcp, &paths(&FOUR[i + 1..], "claude")).await?;
    }
    until("the whole tree at the top", SOON, async || {
        let out = at[0].ok("switchboard machines").await?;
        ensure!(
            out == "homeserver  homeserver  answering\n\
                    \x20 homeserver/workstation  answering\n\
                    \x20   homeserver/workstation/studio  answering\n",
            "it is {out}"
        );
        Ok(Some(()))
    })
    .await?;
    let shown = at[3].ok("switchboard control").await?;
    let expected = format!(
        "Controlled by {}, connected.\nAbove it: {}.\n",
        ALEX.signed(&["workstation"]),
        ALEX.signed(&["homeserver", "laptop"])
    );
    ensure!(shown == expected, "studio says {shown}");
    Ok(())
}

async fn far_end(at: &[Account], top: &mut Mcp) -> Result<()> {
    let agent = format!("{STUDIO}/claude");
    let session = top
        .start(json!({ "agent": agent, "prompt": "ask mark-colour|red|blue" }))
        .await?;
    ensure!(
        session.starts_with(&format!("{STUDIO}/")),
        "the session is called {session}"
    );
    let asking = top.wait_for(&session, "waiting", SOON).await?;
    ensure!(
        asking["pending"]["questions"][0]["question"] == "mark-colour",
        "it asks {asking}"
    );
    top.call(
        "respond",
        json!({ "session": session, "request": asking["pending"]["id"], "answer": "blue" }),
    )
    .await?;
    says(top, &session, "answered: blue").await?;

    let data = base64::engine::general_purpose::STANDARD.encode("for studio only");
    top.call(
        "send",
        json!({ "session": session, "message": "reply got-it",
                "attachments": [{ "name": "mark-file.txt", "data": data }] }),
    )
    .await?;
    says(top, &session, "got-it").await?;
    for (name, account) in FOUR.iter().zip(at) {
        let files = account
            .ok("find \"$HOME\" -name '*mark-file.txt' -exec cat {} +")
            .await?;
        let expected = if *name == "studio" {
            "for studio only"
        } else {
            ""
        };
        ensure!(files == expected, "{name} has the file as {files:?}");
    }

    send(top, &session, "slow 60000 mark-stop").await?;
    let working = top.call("wait", json!({ "session": session, "seconds": 0 }));
    let working = working.await?;
    ensure!(working["state"] == "working", "nothing to stop: {working}");
    top.call("stop", json!({ "session": session })).await?;
    top.wait_for(&session, "idle", SOON).await?;
    // The agent counts its turns itself: the question, the file, the one that was stopped and this one.
    send(top, &session, "count").await?;
    says(top, &session, "turn 4").await?;

    let found_here = found(top, "mark-colour").await?;
    ensure!(
        found_here == [session.as_str()],
        "history has {found_here:?}"
    );
    top.call("stop", json!({ "session": session, "mode": "close" }))
        .await?;
    let one = top.call("history", json!({ "session": session })).await?;
    ensure!(
        one.to_string().contains(&session) && one.to_string().contains("mark-colour"),
        "history of a closed session: {one}"
    );
    Ok(())
}

/// Work asked for at one place to run at another, both as places in the row.
const JOBS: [(usize, usize); 9] = [
    (0, 0),
    (0, 1),
    (0, 2),
    (0, 3),
    (1, 1),
    (1, 3),
    (2, 2),
    (2, 3),
    (3, 3),
];

fn mark(from: usize, on: usize) -> String {
    format!("job-{}-on-{}", FOUR[from], FOUR[on])
}

async fn jobs_of(from: usize, mcp: &mut Mcp) -> Result<()> {
    for (_, on) in JOBS.iter().filter(|(f, _)| *f == from) {
        let agent = paths(&FOUR[from + 1..=*on], "claude").pop();
        let text = mark(from, *on);
        let session = mcp
            .start(json!({ "agent": agent, "prompt": format!("reply {text}") }))
            .await?;
        says(mcp, &session, &text).await?;
    }
    Ok(())
}

async fn side_by_side(at: &[Account], fronts: &mut [Mcp]) -> Result<()> {
    let agent = format!("{STUDIO}/claude");
    let meanwhile = slow_on(&mut fronts[0], &agent, 5000, "mark-meanwhile").await?;
    let [a, b, c, d] = fronts else {
        bail!("not four front ends")
    };
    tokio::try_join!(jobs_of(0, a), jobs_of(1, b), jobs_of(2, c), jobs_of(3, d))?;

    for (i, mcp) in fronts.iter_mut().enumerate() {
        let (below, above): (Vec<_>, Vec<_>) = JOBS.iter().partition(|(_, on)| *on >= i);
        let mut expected: Vec<(String, String)> = below
            .iter()
            .map(|(from, on)| {
                let agent = paths(&FOUR[i + 1..=*on], "claude").pop();
                (mark(*from, *on), agent.unwrap_or_default())
            })
            .collect();
        expected.sort();
        until(
            &format!("{} to list what runs there and below", at[i].label),
            SOON,
            async || {
                let mut jobs = Vec::new();
                for r in mcp.rows().await? {
                    let title = r["title"].as_str().unwrap_or_default();
                    if let Some(at) = title.find("job-") {
                        let agent = r["agent"].as_str().unwrap_or_default();
                        jobs.push((title[at..].to_owned(), agent.to_owned()));
                    }
                }
                jobs.sort();
                ensure!(jobs == expected, "it lists {jobs:?}");
                Ok(Some(()))
            },
        )
        .await?;
        let everything = at[i].control("/v1/dashboard").await?.to_string();
        for (from, on) in above {
            let text = mark(from, on);
            ensure!(
                !everything.contains(&text) && found(mcp, &text).await?.is_empty(),
                "{} knows of {text} above it",
                at[i].label
            );
        }
    }
    let top = &mut fronts[0];
    top.wait_for(&meanwhile, "idle", SOON).await?;
    exactly_once(&at[3], last(&meanwhile), "mark-meanwhile", 1).await?;
    exactly_once(&at[0], &meanwhile, "mark-meanwhile", 1).await
}

/// Returns how long the top took to lose it.
async fn leave(at: &[Account], top: &mut Mcp) -> Result<Duration> {
    let agent = format!("{STUDIO}/claude");
    let session = slow_on(top, &agent, 4000, "mark-leave").await?;
    let began = Instant::now();
    at[3].ok("switchboard control leave").await?;
    offers(top, &paths(&FOUR[1..3], "claude")).await?;
    let took = began.elapsed();
    ensure!(took < Duration::from_secs(5), "it took {took:?}");
    until("its sessions to be gone at the top", SOON, async || {
        let rows = top.rows().await?;
        let left = rows
            .iter()
            .find(|r| r["session"].as_str().is_some_and(|s| s.starts_with(STUDIO)));
        ensure!(left.is_none(), "{left:?} is still there");
        Ok(Some(()))
    })
    .await?;
    let machines = at[0].ok("switchboard machines").await?;
    ensure!(
        machines.lines().count() == 2 && !machines.contains("studio"),
        "the top still has {machines}"
    );
    top.refusal("start", json!({ "agent": agent, "prompt": "reply no" }))
        .await?;
    top.refusal("send", json!({ "session": session, "message": "reply no" }))
        .await?;

    let near = top
        .start(json!({ "agent": "homeserver/workstation/claude", "prompt": "reply still-here" }))
        .await?;
    says(top, &near, "still-here").await?;
    let studio = at[3].ok("switchboard control").await?;
    ensure!(
        studio == "Nobody controls this machine.\n",
        "studio says {studio}"
    );
    exactly_once(&at[3], last(&session), "mark-leave", 1).await?;
    Ok(took)
}

// ---- a fault in the middle

struct Row {
    at: Vec<Account>,
    machines: Vec<Machine>,
    top: Mcp,
    studio: Mcp,
}

/// Every machine the top has, as (name, answering, why not).
async fn known(top: &Account) -> Result<Vec<(String, bool, String)>> {
    fn walk(machines: &Value, all: &mut Vec<(String, bool, String)>) {
        for m in machines.as_array().into_iter().flatten() {
            let text = |key: &str| m[key].as_str().unwrap_or_default().to_owned();
            all.push((text("name"), m["reachable"] == true, text("reason")));
            walk(&m["below"], all);
        }
    }
    let mut all = Vec::new();
    walk(&top.control("/v1/machines").await?, &mut all);
    Ok(all)
}

impl Row {
    async fn new(lab: &Lab) -> Result<Self> {
        let at = ALEX.row(lab, &FOUR).await?;
        let mut machines = Vec::new();
        for name in FOUR {
            machines.push(lab.machine(name).await?);
        }
        let mut top = ALEX.front(&at[0]).await?;
        offers(&mut top, &paths(&FOUR[1..], "claude")).await?;
        let studio = ALEX.front(&at[3]).await?;
        Ok(Self {
            at,
            machines,
            top,
            studio,
        })
    }

    async fn all_answer(&self) -> Result<()> {
        until("every machine to answer", SILENCE, async || {
            let all = known(&self.at[0]).await?;
            ensure!(all.len() == 3 && all.iter().all(|m| m.1), "{all:?}");
            Ok(Some(()))
        })
        .await
    }

    /// Nothing in all that time was told twice: a session's turns end with different words each.
    async fn told_once(&self) -> Result<()> {
        let told = self.at[0].ok("sort \"$HOME/told\" | uniq -d").await?;
        ensure!(told.is_empty(), "the top was told twice: {told}");
        Ok(())
    }

    /// Breaks the link to `FOUR[broken]` while a turn from the top runs on studio, then mends it.
    async fn fault(
        &mut self,
        broken: usize,
        how: &str,
        cause: impl AsyncFnOnce(&Self) -> Result<()>,
        mend: impl AsyncFnOnce(&Self) -> Result<()>,
    ) -> Result<()> {
        let word = format!("{how}-{}", FOUR[broken]);
        let agent = format!("{STUDIO}/claude");
        let session = slow_on(&mut self.top, &agent, 6000, &word).await?;
        cause(self).await?;
        let during = self.during(broken, &session, &word).await;
        mend(self).await?;
        during.with_context(|| format!("during {word}"))?;
        self.after(&session, &word)
            .await
            .with_context(|| format!("after {word}"))
    }

    async fn during(&mut self, broken: usize, session: &str, word: &str) -> Result<()> {
        unreachable(&mut self.top, session, true, SILENCE).await?;
        let link = FOUR[1..=broken].join("/");
        let named = format!("{link} is not answering");
        until("the top to name the link", SOON, async || {
            let all = known(&self.at[0]).await?;
            let right = all.len() == 3
                && all.iter().enumerate().all(|(i, (_, answers, why))| {
                    let depth = i + 1;
                    *answers == (depth < broken)
                        && (depth != broken || !why.is_empty())
                        && (depth <= broken || *why == named)
                });
            ensure!(right, "it says {all:?}");
            Ok(Some(()))
        })
        .await?;
        for (tool, args) in [
            ("send", json!({ "session": session, "message": "reply no" })),
            (
                "start",
                json!({ "agent": format!("{STUDIO}/claude"), "prompt": "reply no" }),
            ),
        ] {
            let refusal = self.top.refusal(tool, args).await?;
            ensure!(
                refusal.contains(&named) && !refusal.contains("may still happen"),
                "{tool} says {refusal}"
            );
        }
        // Below the break work goes on, and there is more of it.
        let there = last(session);
        exactly_once(&self.at[3], there, &format!("slow 6000 {word}"), 1).await?;
        send(&mut self.studio, there, &format!("reply meanwhile-{word}")).await?;
        says(&mut self.studio, there, &format!("meanwhile-{word}")).await
    }

    async fn after(&mut self, session: &str, word: &str) -> Result<()> {
        unreachable(&mut self.top, session, false, SILENCE).await?;
        self.all_answer().await?;
        let there = last(session);
        says(&mut self.top, session, &format!("meanwhile-{word}")).await?;
        exactly_once(&self.at[0], session, &format!("slow 6000 {word}"), 1).await?;
        let own = [
            (&self.at[0], session.to_owned()),
            (&self.at[1], format!("workstation/studio/{there}")),
            (&self.at[2], there.to_owned()),
            (&self.at[3], there.to_owned()),
        ];
        for (account, name) in &own {
            for (prompt, times) in [
                (format!("slow 6000 {word}"), 1),
                (format!("reply meanwhile-{word}"), 1),
                ("reply no".to_owned(), 0),
            ] {
                let n = prompts(account, name, &prompt).await?;
                ensure!(n == times, "{} has `{prompt}` {n} times", account.label);
            }
        }
        row(&mut self.top, session).await?;
        // The agent's own count: the slow turn, the one meanwhile and this one.
        send(&mut self.top, session, "count").await?;
        says(&mut self.top, session, "turn 3").await?;
        // What the person at the top was told, up to the last turn and so with nothing still to come.
        let told = until("the top to be told", SOON, async || {
            let told = self.at[0].ok("cat \"$HOME/told\"").await?;
            Ok(told
                .lines()
                .any(|l| l.contains(session) && l.ends_with("turn 3"))
                .then_some(told))
        })
        .await?;
        let of = |text: &str| {
            let lines = told.lines().filter(|l| l.contains(session));
            lines.filter(|l| l.ends_with(text)).count()
        };
        ensure!(
            of(&format!("meanwhile-{word}")) == 1 && of("slept") <= 1,
            "the top was told {told}"
        );
        Ok(())
    }
}

pub async fn cut(lab: Lab) -> Result<Notes> {
    let mut row = Row::new(&lab).await?;
    row.fault(
        2,
        "cut",
        async |r| r.machines[1].link(2).disconnect().await,
        async |r| r.machines[1].link(2).connect().await,
    )
    .await?;
    row.fault(
        1,
        "cut",
        async |r| {
            r.machines[1].link(1).disconnect().await?;
            r.machines[1].link(2).disconnect().await
        },
        async |r| {
            r.machines[1].link(1).connect().await?;
            r.machines[1].link(2).connect().await
        },
    )
    .await?;
    row.told_once().await?;
    Ok(vec![
        "the second link cut, then homeserver cut off from both sides: named at the top, and what happened below arrives once".into(),
    ])
}

pub async fn pause(lab: Lab) -> Result<Notes> {
    let mut row = Row::new(&lab).await?;
    for broken in [1, 2] {
        row.fault(
            broken,
            "pause",
            async |r| r.machines[broken].pause().await,
            async |r| r.machines[broken].unpause().await,
        )
        .await?;
    }
    row.told_once().await?;
    Ok(vec![
        "homeserver, then workstation paused: named at the top, and what happened below arrives once".into(),
    ])
}

pub async fn kill(lab: Lab) -> Result<Notes> {
    let mut row = Row::new(&lab).await?;
    for broken in [1, 2] {
        row.fault(
            broken,
            "kill",
            async |r| r.at[broken].kill9().await,
            async |r| r.at[broken].start().await,
        )
        .await?;
    }
    let lost = lost_answers(&mut row).await?;
    row.told_once().await?;
    Ok(vec![
        "kill -9 of homeserver, then of workstation: named at the top, and what happened below arrives once".into(),
        lost,
    ])
}

/// A script that stands ready on a machine, so that it runs the moment it is told to.
struct Armed {
    child: Child,
    lines: Lines<BufReader<ChildStdout>>,
}

impl Armed {
    async fn new(account: &Account, script: &str) -> Result<Self> {
        let mut child = account.spawn(&format!("echo armed; read -r _ || exit; {script}"))?;
        let mut lines = BufReader::new(child.stdout.take().context("no stdout")?).lines();
        lines.next_line().await?.context("it did not start")?;
        Ok(Self { child, lines })
    }

    /// What it prints, as one line.
    async fn fire(mut self, after: Duration) -> Result<String> {
        tokio::time::sleep(after).await;
        let mut stdin = self.child.stdin.take().context("no stdin")?;
        stdin.write_all(b"now\n").await?;
        let answer = self.lines.next_line().await?;
        self.child.wait().await?;
        Ok(answer.unwrap_or_default())
    }
}

const LOST: u64 = 16;

/// Kills the one in the middle while a message is on its way through it, a little later each time. The
/// message may have arrived or not, and the answer has to be true to that. Every other time it goes through the
/// MCP tool, which goes on to wait for the turn and must not call the message lost when only that fails.
async fn lost_answers(row: &mut Row) -> Result<String> {
    let session = row
        .top
        .start(json!({ "agent": format!("{STUDIO}/claude"), "prompt": "count" }))
        .await?;
    says(&mut row.top, &session, "turn 1").await?;
    let (mut answered, mut unsure, mut refused, mut arrived) = (0, 0, 0, 0);
    for round in 0..LOST {
        let word = format!("lost-{round}");
        let ask = format!(
            "curl -sS -m 25 --unix-socket \"$HOME/state/control.sock\" \
             -d '{{\"message\":\"reply {word}\"}}' http://x/v1/sessions/{}/send",
            segment(&session)
        );
        let tool = round % 2 == 1;
        let message = match tool {
            true => None,
            false => Some(Armed::new(&row.at[0], &ask).await?),
        };
        let kill = "kill -9 \"$(cat \"$HOME/serve.pid\")\"";
        let kill = Armed::new(&row.at[1], kill).await?;
        let said = async {
            if let Some(message) = message {
                return message.fire(Duration::ZERO).await;
            }
            let args = json!({ "session": session, "message": format!("reply {word}") });
            Ok(row.top.raw("send", args).await?.to_string())
        };
        let (answer, killed) = tokio::join!(said, kill.fire(Duration::from_millis(5 + round * 4)));
        killed?;
        let answer = answer?;
        row.at[1].start().await?;
        // Asking makes the top dial at once; on its own it waits longer after every loss.
        until("homeserver to answer again", SOON, async || {
            let ask = json!({ "session": session, "seconds": 0 });
            Ok((row.top.raw("wait", ask).await?["isError"] != true).then_some(()))
        })
        .await?;
        row.top.wait_for(&session, "idle", SOON).await?;
        let n = prompts(&row.at[3], last(&session), &word).await?;
        arrived += n;
        let it: Value = serde_json::from_str(&answer).with_context(|| answer.clone())?;
        let accepted = match tool {
            true => it["isError"] != true && it["failed"].is_null(),
            false => it["error"].is_null(),
        };
        let (least, most) = if accepted {
            answered += 1;
            (1, 1)
        } else if answer.contains("may still happen") {
            unsure += 1;
            (0, 1)
        } else {
            refused += 1;
            (0, 0)
        };
        ensure!(
            (least..=most).contains(&n),
            "{word} ran {n} times, and the answer was {answer}"
        );
    }
    send(&mut row.top, &session, "count").await?;
    says(&mut row.top, &session, &format!("turn {}", arrived + 2)).await?;
    Ok(format!(
        "homeserver killed with a message on its way, {LOST} times: {answered} answered, {unsure} “may still happen”, {refused} refused; {arrived} ran, each once"
    ))
}

// ---- rings

async fn sees_loop(account: &Account, mcp: &mut Mcp, machine: &str) -> Result<()> {
    until(
        &format!("{} to show the loop", account.label),
        SOON,
        async || {
            let machines = account.ok("switchboard machines").await?;
            let control = account.ok("switchboard control").await?;
            ensure!(
                machines.lines().count() == 1
                    && machines.starts_with(machine)
                    && machines.contains("a loop:")
                    && control.contains("loop"),
                "it says {machines}{control}"
            );
            Ok(Some(()))
        },
    )
    .await?;
    offers(mcp, &["claude".to_owned()]).await?;
    let agent = format!("{machine}/claude");
    let refusal = mcp
        .refusal("start", json!({ "agent": agent, "prompt": "reply round" }))
        .await?;
    ensure!(!refusal.contains("may still happen"), "{refusal}");
    Ok(())
}

pub async fn ring(lab: Lab) -> Result<Notes> {
    let mut at = Vec::new();
    let mut fronts = Vec::new();
    for name in FOUR {
        let account = ALEX.start(&lab, name).await?;
        fronts.push(ALEX.front(&account).await?);
        at.push(account);
    }
    // Two halves, then the two links that join them into a ring, each allowed before the other is known.
    ALEX.pair(&at[0], &at[1], &FOUR[..2]).await?;
    ALEX.pair(&at[2], &at[3], &FOUR[2..]).await?;
    for (main, machine) in [(1, 2), (3, 0)] {
        let code = open_code(&at[machine]).await?;
        at[main]
            .ok(&format!(
                "echo {code} | nohup switchboard add {}:8788 >\"$HOME/add.log\" 2>&1 &",
                FOUR[machine]
            ))
            .await?;
    }
    for machine in [2, 0] {
        until("both to be asked", SOON, async || {
            Ok(upstream(&at[machine]).await?["request"]
                .is_object()
                .then_some(()))
        })
        .await?;
    }
    tokio::try_join!(
        at[2].ok("switchboard control allow"),
        at[0].ok("switchboard control allow")
    )?;
    for (i, mcp) in fronts.iter_mut().enumerate() {
        sees_loop(&at[i], mcp, FOUR[(i + 1) % 4]).await?;
    }
    // Each still works for itself, and nothing went round.
    for (i, mcp) in fronts.iter_mut().enumerate() {
        let text = format!("alone-{}", FOUR[i]);
        let session = mcp
            .start(json!({ "prompt": format!("reply {text}") }))
            .await?;
        says(mcp, &session, &text).await?;
        let rows = mcp.rows().await?;
        ensure!(rows.len() == 1, "{} has {rows:?}", at[i].label);
    }

    at[3].ok("switchboard machines remove laptop").await?;
    sits_under(&at[3], &["workstation", "homeserver", "laptop"]).await?;
    offers(&mut fronts[0], &paths(&FOUR[1..], "claude")).await?;
    far_end(&at, &mut fronts[0]).await?;

    let code = open_code(&at[0]).await?;
    let refused = at[3]
        .feed("switchboard add laptop:8788", &format!("{code}\n"))
        .await?;
    ensure!(
        refused.code == 1
            && refused.all().contains(
                "laptop is above this switchboard: it already controls this one, directly or through others. Controlling it would make a loop."
            ),
        "studio adding laptop exited {}: {}",
        refused.code,
        refused.all()
    );
    let laptop = upstream(&at[0]).await?;
    ensure!(
        laptop["request"].is_null() && laptop["upstream"].is_null(),
        "laptop was asked: {laptop}"
    );
    ensure!(
        known(&at[3]).await?.is_empty(),
        "studio has a machine after all"
    );
    Ok(vec![
        "a ring closed from two sides at once: all four show it and pass nothing on, until one link is removed".into(),
        "the last one asking to control the first is refused, with the reason".into(),
    ])
}

// ---- two people

struct Someone {
    who: &'static Person,
    at: Vec<Account>,
    fronts: Vec<Mcp>,
    /// Sessions by the place they run at, as the top calls them.
    sessions: Vec<String>,
}

impl Someone {
    async fn new(lab: &Lab, who: &'static Person) -> Result<Self> {
        let at = who.row(lab, &FOUR).await?;
        let mut fronts = Vec::new();
        for account in &at {
            fronts.push(who.front(account).await?);
        }
        let agents = paths(&FOUR[1..], who.agent);
        offers(&mut fronts[0], &agents).await?;
        let mut sessions = Vec::new();
        for (agent, name) in agents.iter().zip(FOUR) {
            let text = format!("secret-of-{}-on-{name}", who.user);
            let session = fronts[0]
                .start(json!({ "agent": agent, "prompt": format!("reply {text}") }))
                .await?;
            says(&mut fronts[0], &session, &text).await?;
            sessions.push(session);
        }
        Ok(Self {
            who,
            at,
            fronts,
            sessions,
        })
    }

    /// From each of their machines: everything of theirs, and no trace of `other`. Says for how many of the
    /// other's sessions that was tried, and how many have a name that is theirs too.
    async fn knows_nothing_of(&mut self, other: &Self) -> Result<(u32, u32)> {
        let (mut tried, mut alike) = (0, 0);
        for (i, mcp) in self.fronts.iter_mut().enumerate() {
            offers(mcp, &paths(&FOUR[i + 1..], self.who.agent)).await?;
            until("their own sessions", SOON, async || {
                let rows = mcp.rows().await?;
                ensure!(rows.len() == FOUR.len() - i, "{rows:?}");
                Ok(Some(()))
            })
            .await?;
            let secret = format!("secret-of-{}", other.who.user);
            for path in ["dashboard", "machines", "upstream", "status"] {
                let all = self.at[i].control(&format!("/v1/{path}")).await?;
                let all = all.to_string();
                ensure!(
                    !all.contains(&secret) && !all.contains(&other.who.email()),
                    "{}: {path} has something of {}: {all}",
                    self.at[i].label,
                    other.who.user
                );
            }
            ensure!(
                found(mcp, &secret).await?.is_empty(),
                "{}: history finds {secret}",
                self.at[i].label
            );
            let theirs = other.sessions[i..]
                .iter()
                .zip(paths(&FOUR[i + 1..], other.who.agent));
            for (session, agent) in theirs {
                // As the other one's front end on this machine calls it.
                let host = agent.rsplit_once('/').map(|(host, _)| format!("{host}/"));
                let name = format!("{}{}", host.unwrap_or_default(), last(session));
                let nobody = name.replace(last(session), "no-such-session");
                // Every switchboard picks names of its own, so they can have one in common.
                if self.sessions.iter().any(|s| last(s) == last(session)) {
                    alike += 1;
                    continue;
                }
                tried += 1;
                for (tool, args) in [
                    ("wait", json!({ "seconds": 0 })),
                    ("send", json!({ "message": "reply taken" })),
                    ("history", json!({})),
                    ("stop", json!({ "mode": "close" })),
                ] {
                    let ask = |name: &str| {
                        let mut args = args.clone();
                        args["session"] = json!(name);
                        args
                    };
                    let real = mcp.raw(tool, ask(&name)).await?.to_string();
                    let none = mcp.raw(tool, ask(&nobody)).await?.to_string();
                    ensure!(
                        real == none.replace(last(&nobody), last(&name)),
                        "{}: {tool} tells that {name} exists: {real} / {none}",
                        self.at[i].label
                    );
                }
                let start = json!({ "agent": agent, "prompt": "reply taken" });
                mcp.refusal("start", start).await?;
            }
        }
        ensure!(
            tried > alike,
            "only {tried} sessions tried, {alike} have the same name"
        );
        Ok((tried, alike))
    }
}

pub async fn people(lab: Lab) -> Result<Notes> {
    let (mut alex, mut sam) =
        tokio::try_join!(Someone::new(&lab, &ALEX), Someone::new(&lab, &SAM))?;
    let one = alex.knows_nothing_of(&sam).await?;
    let two = sam.knows_nothing_of(&alex).await?;
    for someone in [&mut alex, &mut sam] {
        for (i, session) in someone.sessions.clone().iter().enumerate() {
            let n = prompts(&someone.at[i], last(session), "reply taken").await?;
            ensure!(n == 0, "someone else wrote to {session}");
            send(&mut someone.fronts[0], session, "count").await?;
            says(&mut someone.fronts[0], session, "turn 2").await?;
        }
    }
    Ok(vec![
        "two chains over the same four machines: from no machine does either person find the other's agents, sessions or names".into(),
        format!("asked for the other's sessions by name: {} times, {} left out because both have one called that", one.0 + two.0, one.1 + two.1),
    ])
}

// ---- length

const EIGHT: [&str; 8] = [
    "hop1", "hop2", "hop3", "hop4", "hop5", "hop6", "hop7", "hop8",
];
const ROUNDS: usize = 7;

fn middle(mut times: Vec<f64>) -> f64 {
    times.sort_by(f64::total_cmp);
    times[times.len() / 2]
}

fn list(numbers: &[f64]) -> String {
    let all: Vec<String> = numbers.iter().map(|n| format!("{n:.0}")).collect();
    all.join(" ")
}

pub async fn long(lab: Lab) -> Result<Notes> {
    let at = ALEX.row(&lab, &EIGHT).await?;
    let mut top = ALEX.front(&at[0]).await?;
    let agents = paths(&EIGHT[1..], "claude");
    offers(&mut top, &agents).await?;

    let (mut works, mut finds) = (Vec::new(), Vec::new());
    for agent in &agents {
        let (mut work, mut find) = (Vec::new(), Vec::new());
        for round in 0..ROUNDS {
            let text = format!("round-{round}");
            let began = Instant::now();
            let session = top
                .start(json!({ "agent": agent, "prompt": format!("reply {text}") }))
                .await?;
            let done = top.wait_for(&session, "idle", SOON).await?;
            work.push(began.elapsed().as_secs_f64() * 1000.0);
            ensure!(done["reply"] == text, "{agent} says {done}");
            let began = Instant::now();
            let one = top.call("history", json!({ "session": session })).await?;
            find.push(began.elapsed().as_secs_f64() * 1000.0);
            ensure!(one.to_string().contains(&text), "history says {one}");
            top.call("stop", json!({ "session": session, "mode": "close" }))
                .await?;
        }
        works.push(middle(work));
        finds.push(middle(find));
    }
    let links = (EIGHT.len() - 1) as f64;
    let per_link = |times: &[f64]| (times[EIGHT.len() - 1] - times[0]) / links;
    let (work, find) = (per_link(&works), per_link(&finds));

    let mut memory = Vec::new();
    for account in &at {
        memory.push(basics::rss(account).await?);
    }
    let sizes: Vec<String> = memory
        .iter()
        .map(|kb| format!("{:.1}", *kb as f64 / 1024.0))
        .collect();
    let report = vec![
        format!(
            "start and wait, ms by number of links 0 to 7: {} (+{work:.0} per link)",
            list(&works)
        ),
        format!(
            "history of one session, ms: {} (+{find:.0} per link)",
            list(&finds)
        ),
        format!("memory of each engine, MB, top first: {}", sizes.join(" ")),
    ];
    ensure!(
        work < 400.0 && find < 200.0 && memory.iter().all(|kb| *kb < basics::LIMIT_KB),
        "too slow or too big: {report:?}"
    );
    Ok(report)
}
