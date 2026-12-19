//! Path globs, the matchers of the `read`, `search` and `edit` capabilities, and the paths they
//! match.
//!
//! A glob is compiled to a list of steps in which every path segment ends with `/`, so `src/**`
//! needs no special case for `src`.

use std::collections::{BTreeSet, HashSet};
use std::fmt;

use super::BadMatcher;

/// How many automaton states deciding one cover may follow. Inclusion can need exponentially
/// many, and the globs may come from a pull request.
const COVER_LIMIT: usize = 1_000_000;

/// A normalised path relative to the worktree root, with the empty path as the root. Normalising
/// a path, and deciding about one that is not UTF-8, is the caller's.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WorktreePath(String);

impl WorktreePath {
    /// Reads `path`; `None` when it is not normalised: a leading or trailing `/`, an empty
    /// segment, or a `.` or `..` segment.
    pub fn parse(path: &str) -> Option<WorktreePath> {
        let normalised = path.is_empty() || !path.split('/').any(|s| matches!(s, "" | "." | ".."));
        normalised.then(|| WorktreePath(path.to_owned()))
    }

    /// The path as written.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A glob over paths relative to the worktree root: `**` is a whole segment that stands for zero
/// or more segments, and `*` and `?` stand for characters of one segment, a leading dot
/// included.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PathGlob {
    canonical: String,
}

impl PathGlob {
    /// Reads a glob.
    ///
    /// # Errors
    ///
    /// The first thing that is not part of the language, such as a class or a `..` segment.
    pub fn parse(text: &str) -> Result<PathGlob, BadMatcher> {
        if text.is_empty() {
            return Err(BadMatcher::Empty);
        }
        if text.contains(char::is_control) {
            return Err(BadMatcher::ControlCharacter);
        }
        if text.starts_with('/') {
            return Err(BadMatcher::AbsolutePath);
        }
        let mut segments: Vec<&str> = Vec::new();
        for segment in text.split('/') {
            match segment {
                "" => return Err(BadMatcher::EmptySegment),
                "." | ".." => return Err(BadMatcher::DotSegment),
                "**" if segments.last() == Some(&"**") => continue,
                "**" => {}
                _ if segment.contains(['[', ']']) => return Err(BadMatcher::Class),
                _ if segment.contains(['{', '}']) => return Err(BadMatcher::Braces),
                _ if segment.contains('\\') => return Err(BadMatcher::Backslash),
                _ if segment.contains("**") => return Err(BadMatcher::PartialDoubleStar),
                _ => {}
            }
            segments.push(segment);
        }
        Ok(PathGlob {
            canonical: segments.join("/"),
        })
    }

    /// Whether the glob matches `path`.
    pub fn matches(&self, path: &WorktreePath) -> bool {
        let steps = Steps::new(self);
        let mut states = steps.start();
        let ends = (!path.0.is_empty()).then_some('/');
        for c in path.0.chars().chain(ends) {
            states = steps.follow(&states, Some(c));
        }
        steps.accept(&states)
    }

    /// Whether every path `other` matches is matched by this glob. A pair that needs more than a
    /// fixed number of automaton states to decide is answered as not covered.
    pub fn covers(&self, other: &PathGlob) -> bool {
        if self == other {
            return true;
        }
        let (wide, narrow) = (Steps::new(self), Steps::new(other));
        // `/`, each character either glob names, and one symbol for all others.
        let symbols: BTreeSet<Option<char>> = wide
            .0
            .iter()
            .chain(&narrow.0)
            .filter_map(|step| match step {
                Step::Char(c) => Some(Some(*c)),
                _ => None,
            })
            .chain([None, Some('/')])
            .collect();

        // Walks each state of the narrow glob with all the states the wide one can be in.
        let mut followed = 0;
        let mut seen = HashSet::new();
        let mut open: Vec<(usize, Vec<usize>, bool)> = Vec::new();
        let start = wide.start();
        open.extend(
            narrow
                .start()
                .into_iter()
                .map(|state| (state, start.clone(), true)),
        );
        while let Some(pair) = open.pop() {
            let (state, states, at_segment_start) = &pair;
            if narrow.accept(&[*state]) && !wide.accept(states) {
                return false;
            }
            for &symbol in &symbols {
                // No path has an empty segment.
                if symbol == Some('/') && *at_segment_start {
                    continue;
                }
                followed += 1;
                if followed > COVER_LIMIT {
                    return false;
                }
                let narrow_next = narrow.follow(&[*state], symbol);
                if narrow_next.is_empty() {
                    continue;
                }
                followed += states.len();
                let wide_next = wide.follow(states, symbol);
                for next in narrow_next {
                    followed += wide_next.len();
                    let pair = (next, wide_next.clone(), symbol == Some('/'));
                    if !seen.contains(&pair) {
                        seen.insert(pair.clone());
                        open.push(pair);
                    }
                }
            }
        }
        true
    }
}

/// The canonical form, with repeated `**` segments collapsed into one.
impl fmt::Display for PathGlob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical)
    }
}

/// One step of a compiled glob.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// The character itself, `/` included.
    Char(char),
    /// `?`: any character but `/`.
    Any,
    /// `*`: any number of characters but `/`.
    Run,
    /// `**` between two segments: ends, or goes into a segment with the next step.
    Segments,
    /// `**` inside a segment, until its `/` leads back to the step before.
    Inside,
}

/// A compiled glob: an automaton whose states are the indices of its steps, with one past the
/// last step as the accepting state. Sets of states are sorted.
struct Steps(Vec<Step>);

impl Steps {
    fn new(glob: &PathGlob) -> Steps {
        let mut steps = Vec::new();
        for segment in glob.canonical.split('/') {
            if segment == "**" {
                steps.extend([Step::Segments, Step::Inside]);
                continue;
            }
            steps.extend(segment.chars().map(|c| match c {
                '*' => Step::Run,
                '?' => Step::Any,
                c => Step::Char(c),
            }));
            steps.push(Step::Char('/'));
        }
        Steps(steps)
    }

    /// The states before any character.
    fn start(&self) -> Vec<usize> {
        let mut states = Vec::new();
        self.enter(0, &mut states);
        states
    }

    /// Adds `state` and the states reached from it without a character.
    fn enter(&self, mut state: usize, states: &mut Vec<usize>) {
        loop {
            states.push(state);
            state += match self.0.get(state) {
                Some(Step::Run) => 1,
                Some(Step::Segments) => 2,
                _ => return,
            };
        }
    }

    /// The states after `symbol`, where `None` is a character no glob names.
    fn follow(&self, states: &[usize], symbol: Option<char>) -> Vec<usize> {
        let slash = symbol == Some('/');
        let mut next = Vec::new();
        for &state in states {
            match self.0.get(state) {
                Some(Step::Char(c)) if symbol == Some(*c) => self.enter(state + 1, &mut next),
                Some(Step::Any) if !slash => self.enter(state + 1, &mut next),
                Some(Step::Run) if !slash => self.enter(state, &mut next),
                Some(Step::Segments) if !slash => next.push(state + 1),
                Some(Step::Inside) if slash => self.enter(state - 1, &mut next),
                Some(Step::Inside) => next.push(state),
                _ => {}
            }
        }
        next.sort_unstable();
        next.dedup();
        next
    }

    fn accept(&self, states: &[usize]) -> bool {
        states.last() == Some(&self.0.len())
    }
}
