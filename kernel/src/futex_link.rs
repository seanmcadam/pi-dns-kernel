// Pool-index step for a `futex_next` link.
//
// `0..32` is a thread. `-1` ends the list. Any other value is corrupt and
// must not be scaled into a `THREADS` address.

const FUTEX_THREADS: usize = 32;
const FUTEX_END: i16 = -1;

enum FutexStep {
    End,
    Index(usize),
    Bad,
}

fn futex_step(next: i16) -> FutexStep {
    if next == FUTEX_END {
        return FutexStep::End;
    }
    if next >= 0 {
        let index = next as usize;
        if index < FUTEX_THREADS {
            return FutexStep::Index(index);
        }
    }
    FutexStep::Bad
}

/// Walk `head` through `nexts` the way a wake does. A bad link stops the
/// walk. The count is how many real indexes were visited. The flag is whether
/// a corrupt link was seen.
#[cfg(test)]
fn walk_links(head: i16, nexts: &[i16]) -> (usize, bool) {
    let mut seen = 0usize;
    let mut cur = head;
    loop {
        match futex_step(cur) {
            FutexStep::End => return (seen, false),
            FutexStep::Bad => return (seen, true),
            FutexStep::Index(index) => {
                seen += 1;
                if index >= nexts.len() {
                    return (seen, true);
                }
                cur = nexts[index];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{futex_step, walk_links, FutexStep};

    #[test]
    fn none_ends_and_thirty_two_is_corrupt() {
        assert!(matches!(futex_step(-1), FutexStep::End));
        assert!(matches!(futex_step(0), FutexStep::Index(0)));
        assert!(matches!(futex_step(31), FutexStep::Index(31)));
        assert!(matches!(futex_step(32), FutexStep::Bad));
        assert!(matches!(futex_step(-2), FutexStep::Bad));
    }

    #[test]
    fn wake_stops_on_end_and_on_thirty_two() {
        // One waiter whose link is the normal end.
        assert_eq!(walk_links(0, &[-1]), (1, false));
        // One waiter whose link is past the pool. The waiter counts; the
        // bad link stops the walk instead of being scaled.
        assert_eq!(walk_links(0, &[32]), (1, true));
        // The head itself is past the pool.
        assert_eq!(walk_links(32, &[]), (0, true));
        // Empty list.
        assert_eq!(walk_links(-1, &[]), (0, false));
    }
}
