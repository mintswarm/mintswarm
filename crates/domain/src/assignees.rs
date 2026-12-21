//! Whom an issue's interactions assign, and whom their endings release: the rule the assignment
//! job applies to what it reads.
//!
//! The job acts for some of the issue's interactions, those opened or ended since it last ran.
//! [`changes`] compares them with every open interaction of the issue, and
//! [`Changes::under_approval`] keeps everybody assigned while an approval is awaited. Logins are
//! compared ASCII case-insensitively, as trackers do, and named as they were first listed.

use crate::tracker::Login;

/// An interaction of the issue, as the rule reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedInteraction {
    /// The logins it lists.
    pub logins: Vec<Login>,
    /// Whether the job acts for it.
    pub acted_for: bool,
    /// Whether it has not ended. A blocked and a held one have not.
    pub open: bool,
}

/// Whom to assign to the issue, and whose assignment to remove; nobody is in both.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// The people to assign. One who is assigned already stays as they are.
    pub assign: Vec<Login>,
    /// The people to remove, if the plane assigned them.
    pub remove: Vec<Login>,
}

/// The changes the issue's `interactions` ask for: the people of the open ones the job acts for
/// are assigned, and of those that ended, the people whom no open interaction of the issue lists
/// are removed, whether or not the job acts for the open one.
pub fn changes(interactions: &[ListedInteraction]) -> Changes {
    let logins = |acted_for: bool, open: bool| {
        let mut logins = Vec::new();
        for interaction in interactions {
            if interaction.open == open && (interaction.acted_for || !acted_for) {
                add(&mut logins, &interaction.logins);
            }
        }
        logins
    };
    let needed = logins(false, true);
    let mut remove = logins(true, false);
    remove.retain(|login| !contains(&needed, login));
    Changes {
        assign: logins(true, true),
        remove,
    }
}

impl Changes {
    /// The changes to make when an approval of the issue is `awaited` or not. While it is, the
    /// approver's assignment has no interaction to show for it, so nobody is removed, and the
    /// people of `restore`, whom an earlier run was about to remove, are assigned too. Otherwise
    /// the changes stand and nobody is restored.
    #[must_use]
    pub fn under_approval(mut self, awaited: bool, restore: &[Login]) -> Self {
        if awaited {
            self.remove.clear();
            add(&mut self.assign, restore);
        }
        self
    }
}

/// Whether `logins` holds `login`, in any case.
pub fn contains(logins: &[Login], login: &Login) -> bool {
    logins
        .iter()
        .any(|known| known.0.eq_ignore_ascii_case(&login.0))
}

/// Adds to `logins` those of `more` it does not hold.
fn add(logins: &mut Vec<Login>, more: &[Login]) {
    for login in more {
        if !contains(logins, login) {
            logins.push(login.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Changes, ListedInteraction, changes};
    use crate::tracker::Login;

    fn logins(names: &[&str]) -> Vec<Login> {
        names.iter().map(|name| Login((*name).to_owned())).collect()
    }

    /// An interaction the job acts for.
    fn acted(open: bool, names: &[&str]) -> ListedInteraction {
        ListedInteraction {
            logins: logins(names),
            acted_for: true,
            open,
        }
    }

    /// An open interaction the job does not act for.
    fn other(names: &[&str]) -> ListedInteraction {
        ListedInteraction {
            acted_for: false,
            ..acted(true, names)
        }
    }

    fn change(assign: &[&str], remove: &[&str]) -> Changes {
        Changes {
            assign: logins(assign),
            remove: logins(remove),
        }
    }

    #[test]
    fn no_interaction_changes_nothing() {
        assert_eq!(changes(&[]), Changes::default());
    }

    #[test]
    fn an_open_one_assigns_everyone_it_lists() {
        assert_eq!(
            changes(&[acted(true, &["ann", "bob"])]),
            change(&["ann", "bob"], &[])
        );
    }

    #[test]
    fn an_ended_one_removes_everyone_it_lists() {
        assert_eq!(
            changes(&[acted(false, &["ann", "bob"])]),
            change(&[], &["ann", "bob"])
        );
    }

    #[test]
    fn an_open_one_keeps_the_people_of_an_ended_one() {
        assert_eq!(
            changes(&[acted(false, &["Ann", "bob"]), acted(true, &["ann", "cat"])]),
            change(&["ann", "cat"], &["bob"])
        );
    }

    #[test]
    fn an_open_one_the_job_does_not_act_for_keeps_its_people_and_assigns_nobody() {
        assert_eq!(
            changes(&[other(&["ANN", "cat"]), acted(false, &["ann", "bob"])]),
            change(&[], &["bob"])
        );
    }

    #[test]
    fn a_login_two_interactions_list_is_named_once() {
        assert_eq!(
            changes(&[
                acted(true, &["ann"]),
                acted(true, &["Ann"]),
                acted(false, &["bob"]),
                acted(false, &["BOB"]),
            ]),
            change(&["ann"], &["bob"])
        );
    }

    #[test]
    fn an_awaited_approval_removes_nobody_and_restores() {
        let asked = change(&["ann"], &["bob"]);
        assert_eq!(
            asked.clone().under_approval(true, &[]),
            change(&["ann"], &[])
        );
        assert_eq!(
            asked.under_approval(true, &logins(&["cat", "ANN"])),
            change(&["ann", "cat"], &[])
        );
    }

    #[test]
    fn without_an_awaited_approval_nobody_is_restored() {
        let asked = change(&["ann"], &["bob"]);
        assert_eq!(
            asked.clone().under_approval(false, &logins(&["cat"])),
            asked
        );
    }
}
