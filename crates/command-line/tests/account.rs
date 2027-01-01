//! A process selects its account only once, so this test has a process of its own.

use std::cell::RefCell;

const APP_CLOSED: i32 = 3;

#[test]
fn the_flag_selects_the_account_before_its_cache_is_named() {
    let folder = tempfile::tempdir().unwrap();
    let asked = RefCell::new(None);
    let words = ["teams", "--account", "work", "app", "status"];
    let code = command_line::run(words.map(Into::into), || {
        *asked.borrow_mut() = store::account::process().name().map(str::to_owned);
        Some(folder.path().join("none.sqlite3"))
    });
    assert_eq!(asked.borrow().as_deref(), Some("work"));
    assert_eq!(code, APP_CLOSED);
}
