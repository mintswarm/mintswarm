//! Recall's ranking: which memories match a query, and in what order.
//!
//! A text's words are its runs of Unicode letters, digits and combining marks after NFC
//! normalisation, lower-cased, so a query in Russian matches as one in English does. A memory's
//! rank is the number of distinct query words found among the words of its title,
//! `applies_when` and body; a memory that matches no word is left out, and memories of equal rank
//! are ordered by path.

use std::collections::BTreeSet;

use mintswarm_domain::memory::Scope;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use super::store::StoredMemory;

/// The distinct words of `text`, normalised to NFC: each run of characters that are letters,
/// digits or combining marks, lower-cased.
pub fn words(text: &str) -> BTreeSet<String> {
    let text: String = text.nfc().collect();
    text.split(|c: char| !(c.is_alphanumeric() || is_combining_mark(c)))
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// The memories of `memories` in `scopes`, or in every scope when `scopes` is empty, that match
/// at least one word of `query`: the most distinct matching words first, then by path, and at
/// most `limit` of them.
pub fn rank<'a>(
    memories: &'a [StoredMemory],
    query: &str,
    scopes: &[Scope],
    limit: usize,
) -> Vec<&'a StoredMemory> {
    let query = words(query);
    let mut ranked: Vec<(usize, &StoredMemory)> = memories
        .iter()
        .filter(|stored| scopes.is_empty() || scopes.contains(&stored.memory.scope))
        .filter_map(|stored| {
            let memory = &stored.memory;
            let mut found = words(&memory.title);
            if let Some(applies_when) = &memory.applies_when {
                found.extend(words(applies_when));
            }
            found.extend(words(&memory.body));
            let count = query.intersection(&found).count();
            (count > 0).then_some((count, stored))
        })
        .collect();
    ranked.sort_by(|(a_count, a), (b_count, b)| {
        b_count.cmp(a_count).then_with(|| a.path.cmp(&b.path))
    });
    ranked.truncate(limit);
    ranked.into_iter().map(|(_, stored)| stored).collect()
}
