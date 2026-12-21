//! An issue's title and body with the history that says who made them what they are: the label
//! events and title changes of its timeline, and the edits of its body. Intake trust judges the
//! text by it (`Trust::accepts` in `crates/config`), and the text judged is the text handed on.

use serde::{Deserialize, Serialize};

use crate::ids::IssueNumber;
use crate::tracker::{LabelChange, LabelSetter, Login};

/// An issue's text as one read gave it, with its history. Every time is RFC 3339 in UTC to the
/// second, `YYYY-MM-DDTHH:MM:SSZ`, so times order as their texts do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssueText {
    pub number: IssueNumber,
    pub title: String,
    pub body: String,
    /// The names of the labels the issue carries.
    pub labels: Vec<String>,
    /// Who wrote the issue; `None` when the tracker names no one, such as a deleted account.
    pub author: Option<Login>,
    pub created_at: String,
    /// The label events and title changes, newest first.
    pub events: Vec<TextEvent>,
    /// The edits of the body, newest first. The text at creation is not an edit.
    pub edits: Vec<BodyEdit>,
    /// When the tracker says the body was last edited; `None` for a body never edited.
    pub last_edited_at: Option<String>,
    /// Whether the title changes listed account for the title. When they do not, an unlisted
    /// change may have made it.
    pub title_accounted: bool,
    /// Whether the edits listed account for the body.
    pub body_accounted: bool,
}

/// One event of an issue's timeline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextEvent {
    /// When it happened; `None` for an event the tracker did not show.
    pub at: Option<String>,
    pub change: TextChange,
}

/// What an event changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextChange {
    /// A label was set or removed. An event the tracker did not show is one that names no label,
    /// so it may be any event, a title change included.
    Label(LabelChange),
    /// The title was changed, by this account when the tracker names one.
    Title(Option<LabelSetter>),
}

impl TextEvent {
    /// An event the tracker did not show.
    pub fn unnamed() -> Self {
        Self {
            at: None,
            change: TextChange::Label(LabelChange::default()),
        }
    }

    /// The label change this event is; `None` for a title change.
    pub fn label_change(&self) -> Option<&LabelChange> {
        match &self.change {
            TextChange::Label(change) => Some(change),
            TextChange::Title(_) => None,
        }
    }
}

/// One edit of an issue's body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BodyEdit {
    /// Who made it; `None` when the tracker names no one.
    pub editor: Option<Login>,
    pub at: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_text_round_trips_and_refuses_unknown_fields() {
        let ann = LabelSetter {
            login: Login("ann".to_owned()),
            bot: false,
        };
        let text = IssueText {
            number: IssueNumber(7),
            title: "A \"title\"".to_owned(),
            body: "One\r\ntwo".to_owned(),
            labels: vec!["mintswarm".to_owned()],
            author: None,
            created_at: "2026-12-18T08:00:00Z".to_owned(),
            events: vec![
                TextEvent::unnamed(),
                TextEvent {
                    at: Some("2026-12-18T10:00:00Z".to_owned()),
                    change: TextChange::Title(Some(ann.clone())),
                },
                TextEvent {
                    at: Some("2026-12-18T09:00:00Z".to_owned()),
                    change: TextChange::Label(LabelChange {
                        label: Some("mintswarm".to_owned()),
                        added: true,
                        actor: Some(ann),
                    }),
                },
            ],
            edits: vec![BodyEdit {
                editor: Some(Login("bob".to_owned())),
                at: "2026-12-18T11:00:00Z".to_owned(),
            }],
            last_edited_at: Some("2026-12-18T11:00:00Z".to_owned()),
            title_accounted: true,
            body_accounted: false,
        };
        let json = serde_json::to_value(&text).expect("the text serialises");
        assert_eq!(
            serde_json::from_value::<IssueText>(json.clone()).ok(),
            Some(text)
        );

        for place in [
            "",
            "/events/0",
            "/edits/0",
            "/events/2/change/label",
            "/events/2/change/label/actor",
            "/events/1/change/title",
        ] {
            let mut odd = json.clone();
            odd.pointer_mut(place).expect("the place is there")["odd"] = true.into();
            assert!(
                serde_json::from_value::<IssueText>(odd).is_err(),
                "{place:?}"
            );
        }
    }
}
