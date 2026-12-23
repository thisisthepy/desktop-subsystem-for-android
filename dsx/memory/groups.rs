//! Which of a host's pages can go back to it, on a host whose page holds several of the guest's.
//!
//! The guest's page is 4 KiB. A host whose own page is larger (16 KiB on a Mac) gives memory
//! back only a whole page of its own at a time: four of the guest's. So a page of the guest's
//! that is free is marked here, and the host's page that holds it goes back once all of its
//! pages are free. A page that is used again before then is unmarked. Each host page has its own
//! mark, which says exactly which of its pages are free, so nothing is looked through to find
//! out.

use crate::PAGE;

/// The mark of a host page that went back to the host: what is in it is gone, and it is to be
/// had again ([`Groups::take`]) before anything is written to it.
const GONE: u8 = 1 << 7;

/// The marks of the host pages of a range of memory.
pub(crate) struct Groups {
    // One for each host page: a bit for each guest page of it that is free, and `GONE`.
    marks: Vec<u8>,
    // How many guest pages a host page holds, 7 at most.
    each: u64,
    // Where the last host page ends that a guest page was ever used of.
    used: u64,
}

/// What a change of marks asks the host to do with one of its pages, by the page's byte in the
/// range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Turn {
    /// Every guest page of it is free: it goes back to the host.
    GiveBack(u64),
    /// It went back to the host, and a guest page of it is used again: it is had again.
    Reuse(u64),
}

impl Groups {
    /// Marks for `len` bytes of memory, on a host whose page is `host_page` bytes, a multiple
    /// of the guest's. No page is free yet.
    pub(crate) fn new(len: u64, host_page: u64) -> Self {
        let each = host_page / PAGE;
        assert!(
            host_page % PAGE == 0 && (1..8).contains(&each),
            "a host page holds whole guest pages, seven at most"
        );
        Self {
            // Zeroed memory from the host, which it gives as it is touched.
            marks: vec![0; len.div_ceil(host_page) as usize],
            each,
            used: 0,
        }
    }

    /// How many bytes from the first hold every host page that a guest page was ever used of
    /// ([`Groups::take`]). Nothing past them was ever written.
    pub(crate) fn used(&self) -> u64 {
        self.used
    }

    /// How many bytes a host page has.
    pub(crate) fn host_page(&self) -> u64 {
        self.each * PAGE
    }

    fn all(&self) -> u8 {
        ((1u16 << self.each) - 1) as u8
    }

    /// Whether the host page at byte `group` of the range waits for its other guest pages, or
    /// went back: something is to be done before all of it may be written.
    pub(crate) fn pending(&self, group: u64) -> bool {
        self.marks[(group / self.host_page()) as usize] != 0
    }

    /// Whether the host page at byte `group` of the range went back to the host.
    pub(crate) fn gone(&self, group: u64) -> bool {
        self.marks[(group / self.host_page()) as usize] & GONE != 0
    }

    /// Marks the guest pages from `at` for `len` bytes free, and calls `turn` for each host page
    /// that is to go back now. A host page that they cover whole goes back at once.
    pub(crate) fn free(&mut self, at: u64, len: u64, mut turn: impl FnMut(Turn)) {
        debug_assert!(at % PAGE == 0 && len % PAGE == 0);
        let host_page = self.host_page();
        let all = self.all();
        let mut page = at;
        while page < at + len {
            let group = page - page % host_page;
            let end = (group + host_page).min(at + len);
            let mark = &mut self.marks[(group / host_page) as usize];
            if *mark & GONE == 0 {
                for one in (page - group) / PAGE..(end - group) / PAGE {
                    *mark |= 1 << one;
                }
                if *mark == all {
                    *mark = GONE;
                    turn(Turn::GiveBack(group));
                }
            }
            page = end;
        }
    }

    /// Marks the guest pages from `at` for `len` bytes used, and calls `turn` for each host page
    /// that went back and is to be had again.
    pub(crate) fn take(&mut self, at: u64, len: u64, mut turn: impl FnMut(Turn)) {
        debug_assert!(at % PAGE == 0 && len % PAGE == 0);
        let host_page = self.host_page();
        self.used = self.used.max((at + len).next_multiple_of(host_page));
        let mut page = at;
        while page < at + len {
            let group = page - page % host_page;
            let end = (group + host_page).min(at + len);
            let index = (group / host_page) as usize;
            if self.marks[index] & GONE != 0 {
                // What went back has nothing of any of its pages: the others are free still.
                self.marks[index] = self.all_but(group, page, end);
                turn(Turn::Reuse(group));
            } else {
                for one in (page - group) / PAGE..(end - group) / PAGE {
                    self.marks[index] &= !(1 << one);
                }
            }
            page = end;
        }
    }

    /// The mark of the host page at `group` in which only the guest pages from `from` to `to`
    /// are used.
    fn all_but(&self, group: u64, from: u64, to: u64) -> u8 {
        let mut mark = self.all();
        for one in (from - group) / PAGE..(to - group) / PAGE {
            mark &= !(1 << one);
        }
        mark
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: u64 = 4 * PAGE;

    fn freed(groups: &mut Groups, at: u64, len: u64) -> Vec<Turn> {
        let mut turns = Vec::new();
        groups.free(at, len, |turn| turns.push(turn));
        turns
    }

    fn taken(groups: &mut Groups, at: u64, len: u64) -> Vec<Turn> {
        let mut turns = Vec::new();
        groups.take(at, len, |turn| turns.push(turn));
        turns
    }

    #[test]
    fn nfr1_a_host_page_goes_back_once_its_four_pages_are_free() {
        let mut groups = Groups::new(8 * HOST, HOST);
        assert!(freed(&mut groups, HOST, PAGE).is_empty());
        assert!(freed(&mut groups, HOST + 2 * PAGE, PAGE).is_empty());
        // The same page twice counts once.
        assert!(freed(&mut groups, HOST, PAGE).is_empty());
        assert!(freed(&mut groups, HOST + 3 * PAGE, PAGE).is_empty());
        assert!(groups.pending(HOST));
        assert_eq!(
            freed(&mut groups, HOST + PAGE, PAGE),
            [Turn::GiveBack(HOST)]
        );
        // A page of one that went back is free already.
        assert!(freed(&mut groups, HOST, PAGE).is_empty());
    }

    #[test]
    fn nfr1_a_page_used_again_keeps_its_host_page() {
        let mut groups = Groups::new(8 * HOST, HOST);
        assert!(freed(&mut groups, 0, 3 * PAGE).is_empty());
        assert!(taken(&mut groups, PAGE, PAGE).is_empty());
        assert!(freed(&mut groups, 3 * PAGE, PAGE).is_empty());
        assert_eq!(freed(&mut groups, PAGE, PAGE), [Turn::GiveBack(0)]);
        assert!(!taken(&mut groups, 0, PAGE).is_empty());
        assert!(groups.pending(0), "three of its pages are still free");
        assert!(taken(&mut groups, PAGE, 3 * PAGE).is_empty());
        assert!(!groups.pending(0));
    }

    #[test]
    fn nfr1_whole_host_pages_go_back_at_once_and_come_back_once() {
        let mut groups = Groups::new(8 * HOST, HOST);
        assert_eq!(
            freed(&mut groups, PAGE, 2 * HOST + 3 * PAGE),
            [Turn::GiveBack(HOST), Turn::GiveBack(2 * HOST)]
        );
        assert!(groups.pending(0) && !groups.pending(3 * HOST));
        assert_eq!(
            taken(&mut groups, HOST, 2 * HOST),
            [Turn::Reuse(HOST), Turn::Reuse(2 * HOST)]
        );
        assert!(!groups.pending(HOST) && !groups.pending(2 * HOST));
    }

    #[test]
    fn nfr1_all_that_was_ever_used_goes_back_without_a_look_at_the_rest() {
        let mut groups = Groups::new(8 * HOST, HOST);
        assert_eq!(groups.used(), 0);
        taken(&mut groups, PAGE, PAGE);
        taken(&mut groups, HOST + PAGE, PAGE);
        assert_eq!(groups.used(), 2 * HOST);
        // A page let go of was used all the same.
        freed(&mut groups, HOST + PAGE, PAGE);
        assert_eq!(groups.used(), 2 * HOST);
        let used = groups.used();
        assert_eq!(
            freed(&mut groups, 0, used),
            [Turn::GiveBack(0), Turn::GiveBack(HOST)]
        );
    }

    #[test]
    fn nfr1_a_host_page_as_large_as_the_guest_page_goes_back_with_it() {
        let mut groups = Groups::new(4 * PAGE, PAGE);
        assert_eq!(freed(&mut groups, PAGE, PAGE), [Turn::GiveBack(PAGE)]);
        assert_eq!(taken(&mut groups, PAGE, PAGE), [Turn::Reuse(PAGE)]);
        assert!(!groups.pending(PAGE));
    }
}
