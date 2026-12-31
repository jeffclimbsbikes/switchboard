//! What a person said, turned into the answer an agent's request expects.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::api::{Error, ErrorCode, Result};
use crate::types::{Answer, ApprovalKind, ApprovalOption, Choice, PendingRequest, Question};

const ORDINALS: [&str; 10] = [
    "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth", "tenth",
];

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|err| unreachable!("{err}"))
}

static LEAD_IN: LazyLock<Regex> = LazyLock::new(|| regex(r"^(?:the|option|number|choice|#)\s*"));
static TRAILER: LazyLock<Regex> = LazyLock::new(|| regex(r"\s+(?:one|option)$"));
static LIST: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)\s*,\s*|\s+and\s+"));
static ALLOW_ALWAYS: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)^(?:allow always|always allow|always)\b"));
static ALLOW: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)^(?:allow|yes|yep|yeah|ok|okay|approve|approved|sure|go ahead|do it)\b")
});
static DENY: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)^(?:deny|denied|no|nope|reject|stop|cancel|don't|dont)\b"));

pub fn resolve_answer(request: &PendingRequest, text: &str) -> Result<Answer> {
    match request {
        PendingRequest::Question { questions, .. } => Ok(Answer::Question {
            answers: resolve_questions(questions, text.trim())?,
            note: None,
        }),
        PendingRequest::Approval {
            tool,
            summary,
            options,
            ..
        } => resolve_approval(tool, summary, options, text.trim()),
    }
}

fn bad(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::BadAnswer, message)
}

fn speak_options(question: &Question) -> String {
    let spoken: Vec<String> = (1..)
        .zip(&question.options)
        .map(|(n, option)| format!("{n}, {}", option.label))
        .collect();
    spoken.join("; ")
}

fn normalize(text: &str) -> String {
    text.trim()
        .to_lowercase()
        .trim_end_matches(['.', '!', '?'])
        .trim()
        .to_owned()
}

/// The option meant by its label, its number or its place ("the second one").
fn match_option(question: &Question, raw: &str) -> Result<Option<String>> {
    let said = normalize(raw);
    if let Some(option) = question
        .options
        .iter()
        .find(|o| normalize(&o.label) == said)
    {
        return Ok(Some(option.label.clone()));
    }
    let said = LEAD_IN.replace(&said, "");
    let said = TRAILER.replace(&said, "");
    let number = if !said.is_empty() && said.bytes().all(|b| b.is_ascii_digit()) {
        said.trim_start_matches('0').to_owned()
    } else {
        ORDINALS
            .iter()
            .position(|ordinal| *ordinal == said)
            .map_or(String::new(), |at| (at + 1).to_string())
    };
    if number.is_empty() {
        return Ok(None);
    }
    number
        .parse::<usize>()
        .ok()
        .and_then(|n| question.options.get(n - 1))
        .map(|option| Some(option.label.clone()))
        .ok_or_else(|| {
            bad(format!(
                "There is no option {number}. The options are: {}.",
                speak_options(question)
            ))
        })
}

fn resolve_one(question: &Question, text: &str) -> Result<Choice> {
    let text = text.trim();
    if text.is_empty() {
        return Err(bad(if question.options.is_empty() {
            "What is the answer?".to_owned()
        } else {
            format!("Which one? The options are: {}.", speak_options(question))
        }));
    }
    if question.options.is_empty() {
        return Ok(Choice::One(text.to_owned()));
    }
    if let Some(label) = match_option(question, text)? {
        return Ok(if question.multi_select {
            Choice::Many(vec![label])
        } else {
            Choice::One(label)
        });
    }
    if !question.multi_select {
        return Ok(Choice::One(text.to_owned()));
    }
    let mut labels = Vec::new();
    let mut matched = false;
    for piece in LIST.split(text).map(str::trim).filter(|p| !p.is_empty()) {
        let label = match_option(question, piece)?;
        matched |= label.is_some();
        labels.push(label.unwrap_or_else(|| piece.to_owned()));
    }
    Ok(if matched {
        Choice::Many(labels)
    } else {
        Choice::One(text.to_owned())
    })
}

fn resolve_questions(questions: &[Question], text: &str) -> Result<BTreeMap<String, Choice>> {
    if let [question] = questions {
        return Ok([(question.question.clone(), resolve_one(question, text)?)].into());
    }
    if text.starts_with('{') {
        let given: Map<String, Value> = serde_json::from_str(text)
            .map_err(|_| bad("I could not read that as a JSON object of answers."))?;
        return questions
            .iter()
            .map(|q| Ok((q.question.clone(), given_answer(q, &given)?)))
            .collect();
    }
    let parts: Vec<&str> = text.split(';').collect();
    if parts.len() != questions.len() {
        let asked: Vec<&str> = questions.iter().map(|q| q.question.as_str()).collect();
        return Err(bad(format!(
            "There are {} questions; answer each in order, separated by semicolons: {}",
            questions.len(),
            asked.join("; ")
        )));
    }
    questions
        .iter()
        .zip(parts)
        .map(|(q, part)| Ok((q.question.clone(), resolve_one(q, part)?)))
        .collect()
}

fn given_answer(question: &Question, given: &Map<String, Value>) -> Result<Choice> {
    let by = |key: &str| given.get(key).filter(|value| !value.is_null());
    match by(&question.question).or_else(|| by(question.header.as_deref()?)) {
        Some(Value::String(text)) => resolve_one(question, text),
        Some(Value::Array(items)) => Ok(Choice::Many(
            items
                .iter()
                .map(|item| match item {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                })
                .collect(),
        )),
        _ => Err(bad(format!("No answer given for: {}", question.question))),
    }
}

fn resolve_approval(
    tool: &str,
    summary: &str,
    options: &[ApprovalOption],
    text: &str,
) -> Result<Answer> {
    let lower = text.to_lowercase();
    if let Some(option) = options
        .iter()
        .find(|o| o.id == text || o.label.to_lowercase() == lower)
    {
        return Ok(Answer::Approval {
            option_id: option.id.clone(),
            message: None,
        });
    }
    let pick = |kind: ApprovalKind, message: Option<String>| {
        options
            .iter()
            .find(|o| o.kind == kind)
            .map(|option| Answer::Approval {
                option_id: option.id.clone(),
                message,
            })
            .ok_or_else(|| {
                bad(format!(
                    "That choice is not offered here. Say allow or deny for {tool}."
                ))
            })
    };
    if ALLOW_ALWAYS.is_match(text) {
        return pick(ApprovalKind::AllowAlways, None);
    }
    if ALLOW.is_match(text) {
        return pick(ApprovalKind::AllowOnce, None);
    }
    if let Some(deny) = DENY.find(text) {
        let rest = text[deny.end()..].trim_start_matches(|c: char| {
            c.is_whitespace() || matches!(c, ',' | '.' | ':' | ';' | '-')
        });
        let message = (!rest.is_empty()).then(|| rest.to_owned());
        return pick(ApprovalKind::RejectOnce, message);
    }
    Err(bad(format!(
        "Do you want to allow or deny {tool}? {summary}"
    )))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn question(text: &str, labels: &[&str], multi: bool) -> Value {
        let options: Vec<Value> = labels.iter().map(|l| json!({"label": l})).collect();
        json!({"question": text, "options": options, "multiSelect": multi})
    }

    fn ask(questions: Vec<Value>) -> PendingRequest {
        serde_json::from_value(json!({"id": "r1", "kind": "question", "questions": questions}))
            .unwrap()
    }

    fn approval() -> PendingRequest {
        serde_json::from_value(json!({
            "id": "r2", "kind": "approval", "tool": "deploy", "summary": "ship it",
            "options": [
                {"id": "a", "label": "Allow", "kind": "allow_once"},
                {"id": "b", "label": "Always allow", "kind": "allow_always"},
                {"id": "c", "label": "Deny", "kind": "reject_once"},
            ],
        }))
        .unwrap()
    }

    fn answers(request: &PendingRequest, said: &str) -> Value {
        serde_json::to_value(resolve_answer(request, said).unwrap()).unwrap()["answers"].clone()
    }

    fn refusal(request: &PendingRequest, said: &str) -> String {
        let err = resolve_answer(request, said).unwrap_err();
        assert_eq!(err.code, ErrorCode::BadAnswer);
        err.message
    }

    #[test]
    fn one_question_takes_a_label_a_number_a_place_or_free_text() {
        let request = ask(vec![question("colour?", &["Red", "Blue", "Green"], false)]);
        for (said, expected) in [
            ("blue", "Blue"),
            ("  BLUE. ", "Blue"),
            ("2", "Blue"),
            ("option 3", "Green"),
            ("the second one", "Blue"),
            ("first", "Red"),
            ("purple", "purple"),
        ] {
            assert_eq!(answers(&request, said), json!({"colour?": expected}));
        }
        let open = ask(vec![question("name?", &[], false)]);
        assert_eq!(answers(&open, "Pat"), json!({"name?": "Pat"}));
    }

    #[test]
    fn a_number_out_of_range_or_nothing_lists_the_options() {
        let request = ask(vec![question("colour?", &["Red", "Blue"], false)]);
        assert_eq!(
            refusal(&request, "7"),
            "There is no option 7. The options are: 1, Red; 2, Blue."
        );
        assert!(refusal(&request, "99999999999999999999999").contains("no option 9999"));
        assert_eq!(
            refusal(&request, "  "),
            "Which one? The options are: 1, Red; 2, Blue."
        );
    }

    #[test]
    fn several_choices_split_on_commas_and_and() {
        let request = ask(vec![question(
            "toppings?",
            &["Cheese", "Olives", "Ham"],
            true,
        )]);
        for (said, expected) in [
            ("cheese, olives and 3", json!(["Cheese", "Olives", "Ham"])),
            ("ham", json!(["Ham"])),
            ("anchovies", json!("anchovies")),
        ] {
            assert_eq!(answers(&request, said), json!({"toppings?": expected}));
        }
    }

    #[test]
    fn several_questions_take_semicolons_or_json() {
        let request = ask(vec![
            question("a?", &["x", "y"], false),
            question("b?", &["p", "q"], false),
        ]);
        assert_eq!(answers(&request, "y; 1"), json!({"a?": "y", "b?": "p"}));
        assert_eq!(
            answers(&request, r#"{"a?":"x","b?":["q", 2]}"#),
            json!({"a?": "x", "b?": ["q", "2"]})
        );
        assert!(refusal(&request, "x").starts_with("There are 2 questions"));
        assert_eq!(
            refusal(&request, r#"{"a?":"x"}"#),
            "No answer given for: b?"
        );
        assert!(refusal(&request, "{oops").contains("JSON"));
    }

    #[test]
    fn approvals_understand_yes_always_and_no_with_a_reason() {
        for (said, option, message) in [
            ("yes", "a", None),
            ("Allow", "a", None),
            ("sure!", "a", None),
            ("always", "b", None),
            ("allow always", "b", None),
            ("no", "c", None),
            ("stop", "c", None),
            ("No, use staging instead", "c", Some("use staging instead")),
        ] {
            assert_eq!(
                resolve_answer(&approval(), said).unwrap(),
                Answer::Approval {
                    option_id: option.into(),
                    message: message.map(str::to_owned)
                },
                "{said}"
            );
        }
        assert_eq!(
            refusal(&approval(), "hmm maybe"),
            "Do you want to allow or deny deploy? ship it"
        );
    }
}
