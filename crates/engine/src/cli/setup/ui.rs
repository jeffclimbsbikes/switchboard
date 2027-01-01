//! The terminal: colour, width, drawing and keys. Raw mode is on only while something waits for a key, and
//! is left on every way out, panics included (release builds abort, so a hook does that part).

use std::io::{BufRead, IsTerminal, Read, Write};
use std::sync::Arc;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crossterm::cursor::{Hide, MoveUp, Show};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal::{Clear, ClearType, disable_raw_mode, enable_raw_mode};
use crossterm::{event, queue};
use tokio::signal::unix::{SignalKind, signal};

use super::widgets::{Input, Item, Key, Line, Multi, Picked, Select, Tone, Widget, numbers, wrap};

const KEY_POLL: Duration = Duration::from_millis(20);
const PLAIN_LINE_CAP: u64 = 4096;
const SPINNER: [&str; 4] = ["|", "/", "-", "\\"];

/// The person pressed Ctrl-C, or the process was told to stop.
#[derive(Debug, thiserror::Error)]
#[error("stopped")]
pub struct Stopped;

/// Whether there is someone at a terminal to ask.
pub fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

fn dumb() -> bool {
    std::env::var_os("TERM").is_some_and(|t| t == "dumb")
}

pub fn style(tone: Tone, text: &str, color: bool) -> String {
    let code = match tone {
        Tone::Plain => "",
        Tone::Bold => "1",
        Tone::Dim => "2",
        Tone::Good => "32",
        Tone::Ask => "36",
        Tone::Bad => "31",
        Tone::Cursor => "7",
    };
    if !color || code.is_empty() || text.is_empty() {
        text.to_owned()
    } else {
        format!("\x1b[{code}m{text}\x1b[0m")
    }
}

/// The rows a line takes in a terminal `width` wide, styled.
pub fn render(line: &Line, width: usize, color: bool) -> Vec<String> {
    let usable = width.saturating_sub(1).max(20);
    let lead: usize = line.lead.iter().map(|(_, s)| s.chars().count()).sum();
    let head: String = line.lead.iter().map(|(t, s)| style(*t, s, color)).collect();
    if lead + 8 > usable {
        // Only a long value being typed makes a lead this wide: break it all by characters.
        let all: String = line.lead.iter().map(|(_, s)| s.as_str()).collect();
        return wrap(&(all + &line.text), usable)
            .iter()
            .map(|row| style(line.tone, row, color))
            .collect();
    }
    wrap(&line.text, usable - lead)
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let body = style(line.tone, row, color);
            if i == 0 {
                format!("{head}{body}")
            } else {
                format!("{}{body}", " ".repeat(lead))
            }
        })
        .collect()
}

fn restore() {
    let _ = disable_raw_mode();
    let mut out = std::io::stdout();
    let _ = queue!(out, Show);
    let _ = out.flush();
}

/// Raw mode for as long as it is held.
struct Raw;

impl Raw {
    fn enter() -> std::io::Result<Self> {
        static HOOK: Once = Once::new();
        HOOK.call_once(|| {
            let before = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                restore();
                before(info);
            }));
        });
        enable_raw_mode()?;
        let raw = Raw;
        queue!(std::io::stdout(), Hide)?;
        Ok(raw)
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        restore();
    }
}

fn key_of(event: KeyEvent) -> Option<Option<Key>> {
    if event.kind == KeyEventKind::Release {
        return None;
    }
    let control = event.modifiers.contains(KeyModifiers::CONTROL);
    Some(Some(match event.code {
        KeyCode::Char('c' | 'd') if control => return Some(None),
        KeyCode::Char('u') if control => Key::Clear,
        KeyCode::Char('a') if control => Key::Home,
        KeyCode::Char('e') if control => Key::End,
        KeyCode::Char(_) if control => return None,
        KeyCode::Char(c) => Key::Char(c),
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::Enter => Key::Enter,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Delete => Key::Delete,
        KeyCode::Tab => Key::Tab,
        KeyCode::Esc => Key::Escape,
        _ => return None,
    }))
}

/// A part of the screen that is drawn again and again.
pub struct Live {
    rows: usize,
    _raw: Raw,
}

pub struct Ui {
    color: bool,
    /// No cursor movement: questions are numbered and answered with a line.
    plain: bool,
    stop: Arc<AtomicBool>,
    watcher: tokio::task::JoinHandle<()>,
}

impl Drop for Ui {
    fn drop(&mut self) {
        self.watcher.abort();
    }
}

impl Ui {
    /// From now on an interrupt no longer kills the process: it ends the next wait with [`Stopped`].
    pub fn open() -> std::io::Result<Self> {
        let mut interrupt = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        let mut hangup = signal(SignalKind::hangup())?;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let watcher = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = interrupt.recv() => {}
                    _ = terminate.recv() => {}
                    _ = hangup.recv() => {}
                }
                flag.store(true, Ordering::SeqCst);
            }
        });
        let plain = dumb();
        let color = !plain && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
        Ok(Self {
            color,
            plain,
            stop,
            watcher,
        })
    }

    pub fn plain(&self) -> bool {
        self.plain
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    pub fn width(&self) -> usize {
        rustix::termios::tcgetwinsize(std::io::stdout())
            .ok()
            .map(|size| usize::from(size.ws_col))
            .filter(|w| *w > 0)
            .or_else(|| std::env::var("COLUMNS").ok()?.parse().ok())
            .unwrap_or(80)
    }

    fn rows(&self, lines: &[Line]) -> Vec<String> {
        let width = self.width();
        lines
            .iter()
            .flat_map(|line| render(line, width, self.color))
            .map(|row| if self.plain { ascii(&row) } else { row })
            .collect()
    }

    pub fn show(&self, lines: &[Line]) {
        let mut out = std::io::stdout();
        for row in self.rows(lines) {
            let _ = writeln!(out, "{row}");
        }
        let _ = out.flush();
    }

    pub fn say(&self, tone: Tone, text: &str) {
        self.show(&[Line::new(&[(Tone::Plain, "  ")], tone, text)]);
    }

    /// Something to copy: never broken into rows by us.
    pub fn command(&self, text: &str) {
        println!("    {}", style(Tone::Ask, text, self.color));
    }

    pub fn blank(&self) {
        self.show(&[Line::blank()]);
    }

    /// `✓ Label  value`, the shape of an answered question and a finished step.
    pub fn done(&self, label: &str, value: &str) {
        self.mark(Tone::Good, "✓", label, value);
    }

    pub fn failed(&self, label: &str, value: &str) {
        self.mark(Tone::Bad, "✗", label, value);
    }

    fn mark(&self, tone: Tone, mark: &str, label: &str, value: &str) {
        let mark = format!("  {mark} ");
        let label = if value.is_empty() {
            label.to_owned()
        } else {
            format!("{label:<10} ")
        };
        let lead = [(tone, mark.as_str()), (Tone::Plain, label.as_str())];
        if value.is_empty() {
            let lead = [(tone, mark.as_str())];
            self.show(&[Line::new(&lead, Tone::Plain, label.trim_end())]);
        } else {
            self.show(&[Line::new(&lead, Tone::Plain, value)]);
        }
    }

    pub fn live(&self) -> anyhow::Result<Live> {
        Ok(Live {
            rows: 0,
            _raw: Raw::enter()?,
        })
    }

    pub fn draw(&self, live: &mut Live, lines: &[Line]) {
        let rows = self.rows(lines);
        let mut out = std::io::stdout();
        if let Ok(up @ 1..) = u16::try_from(live.rows) {
            let _ = queue!(out, MoveUp(up));
        }
        let _ = write!(out, "\r");
        let _ = queue!(out, Clear(ClearType::FromCursorDown));
        for row in &rows {
            let _ = write!(out, "{row}\r\n");
        }
        let _ = out.flush();
        live.rows = rows.len();
    }

    /// Takes the drawn part off the screen and leaves raw mode.
    pub fn close(&self, mut live: Live) {
        self.draw(&mut live, &[]);
    }

    /// The next key, or `None` after `wait`. Only while a [`Live`] is held.
    pub async fn key(&self, wait: Duration) -> anyhow::Result<Option<Key>> {
        let end = tokio::time::Instant::now() + wait;
        loop {
            if self.stopped() {
                return Err(Stopped.into());
            }
            while event::poll(Duration::ZERO)? {
                if let Event::Key(pressed) = event::read()? {
                    match key_of(pressed) {
                        Some(Some(key)) => return Ok(Some(key)),
                        Some(None) => return Err(Stopped.into()),
                        None => {}
                    }
                }
            }
            if tokio::time::Instant::now() >= end {
                return Ok(None);
            }
            tokio::time::sleep(KEY_POLL).await;
        }
    }

    async fn run<W: Widget>(&self, widget: &mut W) -> anyhow::Result<W::Out> {
        self.blank();
        let mut live = self.live()?;
        loop {
            self.draw(&mut live, &widget.view());
            if let Some(key) = self.key(Duration::from_secs(3600)).await?
                && let Some(out) = widget.key(key)
            {
                self.close(live);
                return Ok(out);
            }
        }
    }

    /// A line typed at a terminal that keeps its usual line editing.
    async fn line(&self, prompt: &str) -> anyhow::Result<String> {
        print!("{prompt}");
        std::io::stdout().flush()?;
        let mut read = tokio::task::spawn_blocking(|| {
            let mut line = String::new();
            let n = std::io::stdin()
                .lock()
                .take(PLAIN_LINE_CAP)
                .read_line(&mut line)?;
            std::io::Result::Ok((n > 0).then(|| line.trim().to_owned()))
        });
        loop {
            if self.stopped() {
                println!();
                return Err(Stopped.into());
            }
            tokio::select! {
                line = &mut read => return Ok(line??.ok_or(Stopped)?),
                () = tokio::time::sleep(KEY_POLL) => {}
            }
        }
    }

    pub async fn select(&self, mut select: Select) -> anyhow::Result<usize> {
        if !self.plain {
            return self.run(&mut select).await;
        }
        self.blank();
        self.say(Tone::Bold, &select.question);
        if let Some(hint) = &select.hint {
            self.say(Tone::Plain, hint);
        }
        for (i, option) in select.options.iter().enumerate() {
            self.say(Tone::Plain, &format!("{}) {option}", i + 1));
        }
        loop {
            let typed = self
                .line(&format!("  Number [{}]: ", select.at + 1))
                .await?;
            if typed.is_empty() {
                return Ok(select.at);
            }
            if let Some([one]) = numbers(&typed, select.options.len()).as_deref() {
                return Ok(*one);
            }
        }
    }

    pub async fn multi(&self, mut multi: Multi) -> anyhow::Result<Picked> {
        if !self.plain {
            return self.run(&mut multi).await;
        }
        self.blank();
        self.say(Tone::Bold, &multi.question);
        if let Some(hint) = &multi.hint {
            self.say(Tone::Plain, hint);
        }
        loop {
            for (i, Item { label, on }) in multi.items.iter().enumerate() {
                let mark = if *on { "x" } else { " " };
                self.say(Tone::Plain, &format!("{}) [{mark}] {label}", i + 1));
            }
            if let Some(add) = &multi.add {
                self.say(Tone::Plain, &format!("+) {add}"));
            }
            self.say(Tone::Dim, "Numbers switch on or off; enter confirms.");
            let typed = self.line("  > ").await?;
            if typed == "+" && multi.add.is_some() {
                return Ok(Picked::Add(multi.items));
            }
            if typed.is_empty() && (multi.optional || multi.items.iter().any(|i| i.on)) {
                return Ok(Picked::Done(multi.items));
            }
            for i in numbers(&typed, multi.items.len()).unwrap_or_default() {
                multi.items[i].on = !multi.items[i].on;
            }
        }
    }

    pub async fn input(&self, mut input: Input) -> anyhow::Result<String> {
        if !self.plain {
            return self.run(&mut input).await;
        }
        self.blank();
        self.say(Tone::Bold, &input.question);
        if let Some(hint) = &input.hint {
            self.say(Tone::Plain, hint);
        }
        let initial = input.value();
        if !initial.is_empty() {
            let now = format!("Now {initial}; enter keeps it, - clears it.");
            self.say(Tone::Dim, &now);
        }
        loop {
            let typed = self.line("  > ").await?;
            match typed.as_str() {
                "" => {}
                "-" => input.key(Key::Clear).map_or((), drop),
                text => {
                    input.key(Key::Clear);
                    text.chars().for_each(|c| drop(input.key(Key::Char(c))));
                }
            }
            if let Some(value) = input.submit() {
                return Ok(value);
            }
            self.show(&input.view()[1..]);
        }
    }

    /// Shows a spinner until `work` is done.
    pub async fn spin<T>(&self, label: &str, work: impl Future<Output = T>) -> anyhow::Result<T> {
        if self.plain {
            self.say(Tone::Plain, &format!("{label}…"));
        }
        let mut live = (!self.plain).then(|| self.live()).transpose()?;
        let mut work = std::pin::pin!(work);
        let mut frame = 0;
        loop {
            if let Some(live) = &mut live {
                let lead = format!("  {} ", SPINNER[frame % SPINNER.len()]);
                let line = Line::new(&[(Tone::Ask, &lead)], Tone::Dim, format!("{label}…"));
                self.draw(live, &[line]);
            }
            frame += 1;
            tokio::select! {
                done = &mut work => {
                    if let Some(live) = live {
                        self.close(live);
                    }
                    return Ok(done);
                }
                key = self.wait(live.is_some()) => key?,
            }
        }
    }

    /// One frame of waiting, in which Ctrl-C counts.
    async fn wait(&self, raw: bool) -> anyhow::Result<()> {
        const FRAME: Duration = Duration::from_millis(120);
        if raw {
            self.key(FRAME).await?;
        } else {
            tokio::time::sleep(FRAME).await;
            if self.stopped() {
                return Err(Stopped.into());
            }
        }
        Ok(())
    }
}

fn ascii(row: &str) -> String {
    row.replace('✓', "ok")
        .replace('✗', "!!")
        .replace(['❯', '›'], ">")
        .replace('…', "...")
        .replace('·', "-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_row_fits_a_narrow_terminal_and_hangs_under_its_mark() {
        let line = Line::new(
            &[(Tone::Good, "  ✓ ")],
            Tone::Plain,
            "Should another switchboard be able to control this one?",
        );
        let rows = render(&line, 40, false);
        assert!(rows.len() > 1);
        assert!(rows.iter().all(|r| r.chars().count() < 40), "{rows:?}");
        assert!(rows[1].starts_with("    "), "{rows:?}");
        assert!(!rows.concat().contains('\x1b'));
        assert!(render(&line, 40, true)[0].contains("\x1b[32m"));
    }
}
