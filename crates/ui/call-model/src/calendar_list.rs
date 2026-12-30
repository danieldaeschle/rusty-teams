//! Calendar list pane logic: group check state, Show all.

/// Groups with more calendars than this hide the ones that are off until Show all.
pub const SHOW_ALL_AFTER: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupCheck {
    All,
    Some,
    None,
}

pub fn group_check(selected: &[bool]) -> GroupCheck {
    match selected.iter().filter(|on| **on).count() {
        0 => GroupCheck::None,
        count if count == selected.len() => GroupCheck::All,
        _ => GroupCheck::Some,
    }
}

/// Indexes of the calendars a group lists: all of them when short or expanded,
/// otherwise the ones turned on plus the primary one.
pub fn listed_calendars(selected: &[bool], primary: &[bool], expanded: bool) -> Vec<usize> {
    let all = 0..selected.len();
    if expanded || selected.len() <= SHOW_ALL_AFTER {
        return all.collect();
    }
    all.filter(|&index| selected[index] || primary.get(index).copied().unwrap_or(false))
        .collect()
}

/// Whether a group offers Show all / Show fewer.
pub fn offers_show_all(count: usize) -> bool {
    count > SHOW_ALL_AFTER
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_group_box_reads_all_some_or_none() {
        assert_eq!(group_check(&[true, true]), GroupCheck::All);
        assert_eq!(group_check(&[true, false]), GroupCheck::Some);
        assert_eq!(group_check(&[false, false]), GroupCheck::None);
    }

    #[test]
    fn a_long_group_lists_the_primary_and_the_ones_on_until_show_all() {
        let mut selected = [false; 8];
        selected[3] = true;
        selected[6] = true;
        let mut primary = [false; 8];
        primary[0] = true;
        assert_eq!(listed_calendars(&selected, &primary, false), [0, 3, 6]);
        assert_eq!(listed_calendars(&selected, &primary, true).len(), 8);
        assert!(offers_show_all(8));
        assert!(!offers_show_all(5));
        assert_eq!(listed_calendars(&[false; 4], &[false; 4], false).len(), 4);
    }
}
