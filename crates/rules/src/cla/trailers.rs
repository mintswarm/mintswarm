//! Co-author trailers: the `Co-authored-by` lines of a commit message's trailer block, and the
//! identity each resolves to, by design §9.2.
//!
//! The trailer block is the message's last paragraph, when the message has more than one. Every
//! line of it whose key is `Co-authored-by`, in any case, is read, whatever other lines share the
//! paragraph, so no co-author written at the end is missed.

use std::num::NonZeroU64;

use mintswarm_config::Cla;
use mintswarm_domain::cla::PrCommit;
use mintswarm_domain::tracker::Login;

use super::attribution::Who;

/// The trailer key, compared ignoring ASCII case.
const KEY: &str = "co-authored-by";

/// The domain of GitHub's noreply addresses.
const NOREPLY: &str = "@users.noreply.github.com";

/// One `Co-authored-by: Name <email>` trailer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trailer {
    /// The name; empty when the value holds only an address.
    pub name: String,
    /// The e-mail, as written.
    pub email: String,
}

impl Trailer {
    /// The trailer as a person is named: `Name <email>`, or `<email>` without a name.
    pub fn identity(&self) -> String {
        identity(&self.name, &self.email)
    }
}

/// `Name <email>`, or `<email>` when `name` is empty.
pub fn identity(name: &str, email: &str) -> String {
    if name.is_empty() {
        format!("<{email}>")
    } else {
        format!("{name} <{email}>")
    }
}

/// What a trailer resolves to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// Its e-mail is under `exempt.trailers`.
    Exempt,
    /// It names this account.
    Account(Who),
    /// It names no account.
    Unresolved,
}

/// The co-author trailers of `message`, in the order written.
pub fn co_authors(message: &str) -> Vec<Trailer> {
    let message = message.replace("\r\n", "\n");
    let mut paragraphs: Vec<Vec<&str>> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for line in message.split('\n') {
        if line.trim().is_empty() {
            if !current.is_empty() {
                paragraphs.push(std::mem::take(&mut current));
            }
        } else {
            current.push(line);
        }
    }
    if !current.is_empty() {
        paragraphs.push(current);
    }
    if paragraphs.len() < 2 {
        return Vec::new();
    }
    let Some(block) = paragraphs.last() else {
        return Vec::new();
    };
    block
        .iter()
        .filter_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim()
                .eq_ignore_ascii_case(KEY)
                .then(|| parse_value(value.trim()))
        })
        .collect()
}

/// `Name <email>` into its name and e-mail; a value without `<…>` is all e-mail.
fn parse_value(value: &str) -> Trailer {
    if let Some(open) = value.rfind('<')
        && let Some(length) = value[open + 1..].find('>')
    {
        return Trailer {
            name: value[..open].trim().to_owned(),
            email: value[open + 1..open + 1 + length].trim().to_owned(),
        };
    }
    Trailer {
        name: String::new(),
        email: value.to_owned(),
    }
}

/// The e-mails of the commit authors the code host resolved, lower-cased, each with its account,
/// the first commit's account winning.
pub fn author_emails(commits: &[PrCommit]) -> Vec<(String, Who)> {
    let mut emails: Vec<(String, Who)> = Vec::new();
    for commit in commits {
        if let (Some(account), Some(email)) = (&commit.author.account, &commit.author.email) {
            let email = email.to_ascii_lowercase();
            if !emails.iter().any(|(known, _)| *known == email) {
                emails.push((email, Who::of(account)));
            }
        }
    }
    emails
}

/// What `trailer` resolves to, in design §9.2's order: an exempt e-mail, a noreply address, the
/// e-mail of a resolved commit author (`author_emails`, lower-cased), or nothing.
pub fn resolve(trailer: &Trailer, cla: &Cla, author_emails: &[(String, Who)]) -> Resolution {
    if cla
        .exempt_trailers()
        .iter()
        .any(|exempt| exempt.eq_ignore_ascii_case(&trailer.email))
    {
        return Resolution::Exempt;
    }
    if let Some(who) = noreply(&trailer.email) {
        return Resolution::Account(who);
    }
    let email = trailer.email.to_ascii_lowercase();
    match author_emails.iter().find(|(known, _)| *known == email) {
        Some((_, who)) => Resolution::Account(who.clone()),
        None => Resolution::Unresolved,
    }
}

/// The account a GitHub noreply address names: `<id>+<login>@users.noreply.github.com` gives the
/// login and id, and `<login>@users.noreply.github.com` the login only.
fn noreply(email: &str) -> Option<Who> {
    let split = email.len().checked_sub(NOREPLY.len())?;
    if !email.is_char_boundary(split) || !email[split..].eq_ignore_ascii_case(NOREPLY) {
        return None;
    }
    let local = &email[..split];
    match local.split_once('+') {
        Some((id, login)) => {
            let id = id.parse::<NonZeroU64>().ok()?;
            (!login.is_empty()).then(|| Who {
                login: Login(login.to_owned()),
                id: Some(id),
            })
        }
        None => (!local.is_empty()).then(|| Who {
            login: Login(local.to_owned()),
            id: None,
        }),
    }
}
