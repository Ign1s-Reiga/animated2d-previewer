//! Running independent work on several threads.

/// How many items are worked on at once. Models have few texture pages, and each
/// one being decoded can take 1 GB at worst.
const AT_ONCE: usize = 4;

/// `work` on every item, several at once. The results are in the items' order.
pub fn parallel_map<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let work = &work;
    let mut results = Vec::with_capacity(items.len());
    for group in items.chunks(AT_ONCE) {
        std::thread::scope(|scope| {
            let start = |item| std::thread::Builder::new().spawn_scoped(scope, move || work(item)).map_err(|_| item);
            // All are started before the first is waited for.
            let jobs: Vec<_> = group.iter().map(start).collect();
            results.extend(jobs.into_iter().map(|job| match job {
                // A panic goes on as it would without threads.
                Ok(job) => job.join().unwrap_or_else(|e| std::panic::resume_unwind(e)),
                // The system has no thread left.
                Err(item) => work(item),
            }));
        });
    }
    results
}

#[cfg(test)]
mod tests {
    use std::sync::{Condvar, Mutex};
    use std::time::Duration;

    use super::*;

    #[test]
    fn results_keep_the_order_of_the_items() {
        // The first of each group ends last.
        let slow_first = |n: &usize| {
            std::thread::sleep(Duration::from_millis(if n % AT_ONCE == 0 { 20 } else { 0 }));
            n * 2
        };
        for count in [0, 1, AT_ONCE, 2 * AT_ONCE + 1] {
            let items: Vec<_> = (0..count).collect();
            assert_eq!(parallel_map(&items, slow_first), items.iter().map(|n| n * 2).collect::<Vec<_>>());
        }
    }

    #[test]
    fn a_group_runs_at_the_same_time() {
        let (started, changed) = (Mutex::new(0), Condvar::new());
        let saw_all = parallel_map(&[(); AT_ONCE], |()| {
            let mut count = started.lock().unwrap();
            *count += 1;
            changed.notify_all();
            !changed.wait_timeout_while(count, Duration::from_secs(10), |n| *n < AT_ONCE).unwrap().1.timed_out()
        });
        assert_eq!(saw_all, [true; AT_ONCE]);
    }
}
