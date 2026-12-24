use std::collections::HashMap;
use std::sync::Mutex;

use crate::receipts::locked;

/// Numbers member changes and requests in one row, to tell an answer that was asked for before a
/// change from a newer one.
#[derive(Default)]
pub(crate) struct MemberChanges(Mutex<Numbers>);

#[derive(Default)]
struct Numbers {
    newest: u64,
    by_chat: HashMap<String, u64>,
}

impl MemberChanges {
    pub(crate) fn note(&self, chat_id: &str) {
        let mut numbers = locked(&self.0);
        numbers.newest += 1;
        let newest = numbers.newest;
        numbers.by_chat.insert(chat_id.to_owned(), newest);
    }

    /// Numbers a request before it starts, for [`Self::changed_since`] when the answer is there.
    pub(crate) fn ask(&self) -> u64 {
        let mut numbers = locked(&self.0);
        numbers.newest += 1;
        numbers.newest
    }

    pub(crate) fn changed_since(&self, chat_id: &str, asked: u64) -> bool {
        locked(&self.0)
            .by_chat
            .get(chat_id)
            .is_some_and(|change| *change > asked)
    }
}
