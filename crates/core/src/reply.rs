//! One reply per item (#339, #926 design §4.3, §5.6 and §7.1): the reply rules over a set's
//! stored questions.

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the replies store calls the checks in the next part")
)]
mod check;
#[cfg(test)]
mod check_test;
