//! The questions, as state machines: a key goes in, lines to draw come out. `ui` puts them on a terminal.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Bold,
    Dim,
    Good,
    Ask,
    Bad,
    Cursor,
}

/// `lead` stays in front of the first row; rows `text` wraps into are indented to match it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub lead: Vec<(Tone, String)>,
    pub tone: Tone,
    pub text: String,
}

impl Line {
    pub fn new(lead: &[(Tone, &str)], tone: Tone, text: impl Into<String>) -> Self {
        let lead = lead.iter().map(|(t, s)| (*t, (*s).to_owned())).collect();
        Self {
            lead,
            tone,
            text: text.into(),
        }
    }

    pub fn blank() -> Self {
        Self::new(&[], Tone::Plain, "")
    }
}

/// Without the characters that could move the cursor, recolour or reorder what a person reads.
pub fn clean(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            c if c.is_control() => ' ',
            '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => ' ',
            c => c,
        })
        .collect()
}

/// Rows of at most `width` characters, breaking at spaces where there are any.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    let mut rest: Vec<char> = text.chars().collect();
    while rest.len() > width {
        let space = rest[..=width].iter().rposition(|c| *c == ' ');
        let (end, next) = match space {
            Some(at) if rest[..at].iter().any(|c| *c != ' ') => (at, at + 1),
            _ => (width, width),
        };
        rows.push(rest[..end].iter().collect::<String>().trim_end().to_owned());
        rest.drain(..next);
    }
    rows.push(rest.into_iter().collect());
    rows
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Enter,
    Backspace,
    Delete,
    Tab,
    Escape,
    Clear,
    Char(char),
}

pub trait Widget {
    type Out;
    fn key(&mut self, key: Key) -> Option<Self::Out>;
    fn view(&self) -> Vec<Line>;
}

fn question(text: &str, hint: Option<&str>) -> Vec<Line> {
    let mut lines = vec![Line::new(&[(Tone::Ask, "  ? ")], Tone::Bold, text)];
    if let Some(hint) = hint {
        lines.push(Line::new(&[(Tone::Plain, "    ")], Tone::Dim, hint));
    }
    lines
}

fn footer(keys: &str) -> Vec<Line> {
    vec![
        Line::blank(),
        Line::new(&[(Tone::Plain, "  ")], Tone::Dim, keys),
    ]
}

/// The part of a long list around the cursor.
fn window(len: usize, at: usize) -> std::ops::Range<usize> {
    const SHOWN: usize = 10;
    let start = at.saturating_sub(SHOWN / 2).min(len.saturating_sub(SHOWN));
    start..len.min(start + SHOWN)
}

fn step(at: usize, len: usize, key: Key) -> usize {
    match key {
        Key::Up | Key::Char('k') => (at + len - 1) % len,
        Key::Down | Key::Char('j') | Key::Tab => (at + 1) % len,
        Key::Home => 0,
        Key::End => len - 1,
        _ => at,
    }
}

/// One of a few.
pub struct Select {
    pub question: String,
    pub hint: Option<String>,
    pub options: Vec<String>,
    pub at: usize,
}

impl Select {
    pub fn new(question: impl Into<String>, options: &[&str], at: usize) -> Self {
        Self {
            question: question.into(),
            hint: None,
            options: options.iter().map(|o| (*o).to_owned()).collect(),
            at,
        }
    }

    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
}

impl Widget for Select {
    type Out = usize;

    fn key(&mut self, key: Key) -> Option<usize> {
        if key == Key::Enter {
            return Some(self.at);
        }
        self.at = step(self.at, self.options.len().max(1), key);
        None
    }

    fn view(&self) -> Vec<Line> {
        let mut lines = question(&self.question, self.hint.as_deref());
        for i in window(self.options.len(), self.at) {
            let (mark, tone) = if i == self.at {
                ("  ❯ ", Tone::Ask)
            } else {
                ("    ", Tone::Plain)
            };
            lines.push(Line::new(&[(tone, mark)], tone, &self.options[i]));
        }
        lines.extend(footer("↑↓ choose · enter confirm · ctrl-c stop"));
        lines
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub label: String,
    pub on: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Picked {
    Done(Vec<Item>),
    /// The "add another" row was chosen; ask, then show the list again with it.
    Add(Vec<Item>),
}

/// Any number of a list, at least one, optionally with a row for adding to it.
pub struct Multi {
    pub question: String,
    pub hint: Option<String>,
    pub items: Vec<Item>,
    pub add: Option<String>,
    pub at: usize,
    /// Whether nothing chosen is an answer.
    pub optional: bool,
    note: bool,
}

impl Multi {
    pub fn new(question: impl Into<String>, items: Vec<Item>, add: Option<&str>) -> Self {
        Self {
            question: question.into(),
            hint: None,
            items,
            add: add.map(str::to_owned),
            at: 0,
            optional: false,
            note: false,
        }
    }

    fn rows(&self) -> usize {
        self.items.len() + usize::from(self.add.is_some())
    }
}

impl Widget for Multi {
    type Out = Picked;

    fn key(&mut self, key: Key) -> Option<Picked> {
        self.note = false;
        let on_add = self.add.is_some() && self.at == self.items.len();
        match key {
            Key::Enter | Key::Char(' ') if on_add => {
                return Some(Picked::Add(self.items.clone()));
            }
            Key::Char(' ') => {
                if let Some(item) = self.items.get_mut(self.at) {
                    item.on = !item.on;
                }
            }
            Key::Enter if self.optional || self.items.iter().any(|i| i.on) => {
                return Some(Picked::Done(self.items.clone()));
            }
            Key::Enter => self.note = true,
            _ => self.at = step(self.at, self.rows().max(1), key),
        }
        None
    }

    fn view(&self) -> Vec<Line> {
        let mut lines = question(&self.question, self.hint.as_deref());
        for i in window(self.rows(), self.at) {
            let here = i == self.at;
            let cursor = if here { "  ❯ " } else { "    " };
            let tone = if here { Tone::Ask } else { Tone::Plain };
            lines.push(match self.items.get(i) {
                Some(item) => {
                    let (mark, mark_tone) = if item.on {
                        ("[x] ", Tone::Good)
                    } else {
                        ("[ ] ", Tone::Dim)
                    };
                    Line::new(&[(tone, cursor), (mark_tone, mark)], tone, &item.label)
                }
                None => Line::new(
                    &[(tone, cursor), (tone, "+   ")],
                    tone,
                    self.add.as_deref().unwrap_or_default(),
                ),
            });
        }
        if self.note {
            lines.push(Line::new(
                &[(Tone::Plain, "    ")],
                Tone::Bad,
                "Choose at least one, with space.",
            ));
        }
        lines.extend(footer(
            "↑↓ move · space choose · enter confirm · ctrl-c stop",
        ));
        lines
    }
}

type Check = Box<dyn Fn(&str) -> Result<(), String>>;
type Complete = Box<dyn Fn(&str) -> Vec<String>>;

/// One line of text.
pub struct Input {
    pub question: String,
    pub hint: Option<String>,
    value: Vec<char>,
    cursor: usize,
    check: Check,
    complete: Option<Complete>,
    shape: Option<fn(&str) -> String>,
    problem: Option<String>,
    offered: Vec<String>,
}

const INPUT_LIMIT: usize = 512;

impl Input {
    pub fn new(question: impl Into<String>, initial: &str) -> Self {
        let value: Vec<char> = initial.chars().collect();
        Self {
            question: question.into(),
            hint: None,
            cursor: value.len(),
            value,
            check: Box::new(|_| Ok(())),
            complete: None,
            shape: None,
            problem: None,
            offered: Vec::new(),
        }
    }

    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn check(mut self, check: impl Fn(&str) -> Result<(), String> + 'static) -> Self {
        self.check = Box::new(check);
        self
    }

    /// What Tab offers: every whole value that starts with what is typed.
    pub fn complete(mut self, complete: impl Fn(&str) -> Vec<String> + 'static) -> Self {
        self.complete = Some(Box::new(complete));
        self
    }

    /// Reformats the value after every change; the cursor then stays at the end.
    pub fn shape(mut self, shape: fn(&str) -> String) -> Self {
        self.shape = Some(shape);
        self
    }

    pub fn value(&self) -> String {
        self.value.iter().collect()
    }

    fn set(&mut self, text: &str) {
        self.value = text.chars().take(INPUT_LIMIT).collect();
        self.cursor = self.value.len();
    }

    fn tab(&mut self) {
        let Some(complete) = &self.complete else {
            return;
        };
        let typed = self.value();
        let found = complete(&typed);
        let Some(first) = found.first() else {
            return;
        };
        let common = found.iter().fold(first.chars().count(), |n, other| {
            first
                .chars()
                .zip(other.chars())
                .take_while(|(a, b)| a == b)
                .count()
                .min(n)
        });
        if common > typed.chars().count() || found.len() == 1 {
            self.set(&first.chars().take(common).collect::<String>());
        }
        if found.len() > 1 {
            self.offered = found;
        }
    }

    pub fn submit(&mut self) -> Option<String> {
        let value = self.value().trim().to_owned();
        match (self.check)(&value) {
            Ok(()) => Some(value),
            Err(problem) => {
                self.problem = Some(problem);
                None
            }
        }
    }
}

impl Widget for Input {
    type Out = String;

    fn key(&mut self, key: Key) -> Option<String> {
        self.problem = None;
        self.offered.clear();
        let mut changed = false;
        match key {
            Key::Enter => return self.submit(),
            Key::Tab => self.tab(),
            Key::Left => self.cursor = self.cursor.saturating_sub(1),
            Key::Right => self.cursor = (self.cursor + 1).min(self.value.len()),
            Key::Home => self.cursor = 0,
            Key::End => self.cursor = self.value.len(),
            Key::Clear => {
                self.set("");
                changed = true;
            }
            Key::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                self.value.remove(self.cursor);
                changed = true;
            }
            Key::Delete if self.cursor < self.value.len() => {
                self.value.remove(self.cursor);
                changed = true;
            }
            Key::Char(c) if !c.is_control() && self.value.len() < INPUT_LIMIT => {
                self.value.insert(self.cursor, c);
                self.cursor += 1;
                changed = true;
            }
            _ => {}
        }
        if let Some(shape) = self.shape.filter(|_| changed) {
            let shaped = shape(&self.value());
            self.set(&shaped);
        }
        None
    }

    fn view(&self) -> Vec<Line> {
        let mut lines = question(&self.question, self.hint.as_deref());
        let before: String = self.value[..self.cursor].iter().collect();
        let at: String = self
            .value
            .get(self.cursor)
            .map_or_else(|| " ".into(), |c| c.to_string());
        let after: String = self.value.iter().skip(self.cursor + 1).collect();
        // The cursor is part of the lead so it keeps its own tone; long values wrap in `text`.
        lines.push(Line::new(
            &[
                (Tone::Ask, "  › "),
                (Tone::Bold, &before),
                (Tone::Cursor, &at),
            ],
            Tone::Bold,
            after,
        ));
        if let Some(problem) = &self.problem {
            lines.push(Line::new(&[(Tone::Plain, "    ")], Tone::Bad, problem));
        }
        for offer in self.offered.iter().take(8) {
            lines.push(Line::new(&[(Tone::Plain, "    ")], Tone::Dim, clean(offer)));
        }
        let keys = if self.complete.is_some() {
            "tab completes · enter confirm · ctrl-c stop"
        } else {
            "enter confirm · ctrl-c stop"
        };
        lines.extend(footer(keys));
        lines
    }
}

/// A pairing code as it is typed: `XXXX-XXXX-XXXX`, in capitals.
pub fn code_shape(typed: &str) -> String {
    let mut out = String::new();
    for c in typed.chars().filter(char::is_ascii_alphanumeric).take(12) {
        if !out.is_empty() && out.replace('-', "").len() % 4 == 0 {
            out.push('-');
        }
        out.push(c.to_ascii_uppercase());
    }
    out
}

/// The answer to a numbered question on a terminal that cannot move the cursor.
pub fn numbers(typed: &str, len: usize) -> Option<Vec<usize>> {
    typed
        .split([' ', ','])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let n: usize = part.parse().ok()?;
            (1..=len).contains(&n).then(|| n - 1)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys<W: Widget>(widget: &mut W, keys: &[Key]) -> Option<W::Out> {
        keys.iter().find_map(|k| widget.key(*k))
    }

    fn typed(text: &str) -> Vec<Key> {
        text.chars().map(Key::Char).collect()
    }

    fn items(on: &[bool]) -> Vec<Item> {
        let item = |(i, on): (usize, &bool)| Item {
            label: format!("item {i}"),
            on: *on,
        };
        on.iter().enumerate().map(item).collect()
    }

    #[test]
    fn arrows_wrap_around_and_enter_takes_the_one_under_the_cursor() {
        let mut select = Select::new("which", &["a", "b", "c"], 0);
        assert_eq!(keys(&mut select, &[Key::Up, Key::Enter]), Some(2));
        assert_eq!(keys(&mut select, &[Key::Down, Key::Enter]), Some(0));
    }

    #[test]
    fn space_chooses_and_nothing_chosen_is_not_accepted() {
        let mut multi = Multi::new("which", items(&[false, false]), Some("type a path"));
        assert_eq!(keys(&mut multi, &[Key::Enter]), None);
        assert!(multi.view().iter().any(|l| l.text.contains("at least one")));
        let done = keys(&mut multi, &[Key::Down, Key::Char(' '), Key::Enter]);
        assert_eq!(done, Some(Picked::Done(items(&[false, true]))));
    }

    #[test]
    fn the_row_below_the_list_asks_for_another() {
        let mut multi = Multi::new("which", items(&[true]), Some("type a path"));
        let added = keys(&mut multi, &[Key::Down, Key::Enter]);
        assert_eq!(added, Some(Picked::Add(items(&[true]))));
    }

    #[test]
    fn text_is_edited_at_the_cursor_and_checked_on_enter() {
        let mut input = Input::new("name", "").check(|v| match v {
            "abc" => Ok(()),
            _ => Err("not abc".into()),
        });
        keys(&mut input, &typed("ac"));
        assert_eq!(keys(&mut input, &[Key::Enter]), None);
        assert!(input.view().iter().any(|l| l.text == "not abc"));
        keys(&mut input, &[Key::Left, Key::Char('b')]);
        assert_eq!(input.key(Key::Enter).as_deref(), Some("abc"));
    }

    #[test]
    fn tab_completes_as_far_as_the_choices_agree() {
        let all = ["~/code/app/", "~/code/api/"];
        let mut input = Input::new("folder", "~/c").complete(move |typed| {
            all.iter()
                .filter(|a| a.starts_with(typed))
                .map(|a| (*a).to_owned())
                .collect()
        });
        input.key(Key::Tab);
        assert_eq!(input.value(), "~/code/ap");
        assert!(input.view().iter().any(|l| l.text == "~/code/api/"));
        keys(&mut input, &[Key::Char('i'), Key::Tab]);
        assert_eq!(input.value(), "~/code/api/");
    }

    #[test]
    fn a_code_is_grouped_while_typed_and_can_be_deleted_again() {
        let mut input = Input::new("code", "").shape(code_shape);
        keys(&mut input, &typed("7f3k92 qm-xd4tzzz"));
        assert_eq!(input.value(), "7F3K-92QM-XD4T");
        for _ in 0..7 {
            input.key(Key::Backspace);
        }
        assert_eq!(input.value(), "7F3K-9");
        for _ in 0..5 {
            input.key(Key::Backspace);
        }
        assert_eq!(input.value(), "");
    }

    #[test]
    fn wraps_at_spaces_and_splits_what_has_none() {
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap("/a/very/long/path", 6), ["/a/ver", "y/long", "/path"]);
        assert_eq!(wrap("", 6), [""]);
    }

    #[test]
    fn text_from_elsewhere_cannot_steer_the_terminal() {
        assert_eq!(clean("a\x1b[2Jb\r\n\u{202e}c"), "a [2Jb   c");
    }

    #[test]
    fn numbers_stand_for_choices_on_a_plain_terminal() {
        assert_eq!(numbers("1, 3", 3), Some(vec![0, 2]));
        assert_eq!(numbers("4", 3), None);
        assert_eq!(numbers("x", 3), None);
    }
}
