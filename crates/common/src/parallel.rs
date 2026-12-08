//! The browser's shared pool of worker threads for data-parallel work.
//!
//! Engine stages that do the same independent work for many items (computing
//! the style of every element at one tree depth, rasterizing the strips of a
//! frame, decoding a page's images) split it across one process-wide pool
//! instead of starting their own threads. The pool is created on first use
//! and lives until the process exits.
//!
//! The functions here block the calling thread until every item is done, and
//! the caller takes part in the work, so they are safe to call from any
//! thread, including a pool worker (nested calls share the same workers).
//! Results always come back in the order of the input, so the output of a
//! stage does not depend on how many workers ran it.
//!
//! The pool has one worker per available CPU. Set [`THREADS_ENV_VAR`] to a
//! positive whole number to choose a different count; `1` runs everything
//! on the calling thread, which is useful when debugging or profiling.

use rayon::prelude::*;
use std::sync::OnceLock;

/// Environment variable that overrides the number of worker threads, for
/// example `BYUI_BROWSER_THREADS=1`. Read once, when the pool is first used;
/// values that are not positive whole numbers are ignored with a warning.
pub const THREADS_ENV_VAR: &str = "BYUI_BROWSER_THREADS";

/// Stack size of each worker, in bytes. Workers run the same recursive
/// selector matching and painting code as the main thread, so they get the
/// main thread's usual 8 MiB rather than the 2 MiB default for spawned
/// threads.
const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;

/// The pool, or `None` when work runs on the calling thread: one worker was
/// requested, the machine has a single CPU, or the operating system refused
/// to start the workers.
static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();

/// The worker count `value` (the text of [`THREADS_ENV_VAR`]) asks for.
fn requested_threads(value: Option<&str>) -> Option<usize> {
    let value = value?.trim();
    match value.parse::<usize>() {
        Ok(count) if count > 0 => Some(count),
        _ => {
            log::warn!("ignoring {THREADS_ENV_VAR}={value:?}: expected a positive whole number");
            None
        }
    }
}

fn pool() -> Option<&'static rayon::ThreadPool> {
    POOL.get_or_init(|| {
        let available = std::thread::available_parallelism().map_or(1, usize::from);
        let count =
            requested_threads(std::env::var(THREADS_ENV_VAR).ok().as_deref()).unwrap_or(available);
        if count <= 1 {
            log::debug!("parallel work runs on the calling thread");
            return None;
        }
        match rayon::ThreadPoolBuilder::new()
            .num_threads(count)
            .stack_size(WORKER_STACK_BYTES)
            .thread_name(|index| format!("worker-{index}"))
            .build()
        {
            Ok(pool) => {
                log::debug!("started {count} worker threads");
                Some(pool)
            }
            Err(error) => {
                log::warn!("could not start worker threads, continuing without them: {error}");
                None
            }
        }
    })
    .as_ref()
}

/// How many threads [`map`] and [`map_init`] spread work across: the pool's
/// worker count, or `1` when work runs on the calling thread.
pub fn threads() -> usize {
    pool().map_or(1, rayon::ThreadPool::current_num_threads)
}

/// Calls `f` on every item of `items`, possibly on several threads at once,
/// and returns the results in the order of `items`.
///
/// Blocks until every call has returned. `f` must not depend on the order or
/// the thread its calls run on. A panic in `f` is propagated to the caller
/// after the other calls finish. With fewer than two items, `f` runs on the
/// calling thread.
///
/// Splitting has a small fixed cost per call, so use this when one item
/// takes at least a few microseconds; batch cheaper items first.
pub fn map<T, R>(items: &[T], f: impl Fn(&T) -> R + Sync + Send) -> Vec<R>
where
    T: Sync,
    R: Send,
{
    map_init(items, || (), |(), item| f(item))
}

/// Like [`map`], giving `f` mutable scratch state made by `init`.
///
/// `init` runs once for each batch of consecutive items a thread takes (at
/// least once whenever `items` is not empty), so the state is for reusable
/// buffers and caches, not for results: how items are batched is unspecified.
pub fn map_init<T, S, R>(
    items: &[T],
    init: impl Fn() -> S + Sync + Send,
    f: impl Fn(&mut S, &T) -> R + Sync + Send,
) -> Vec<R>
where
    T: Sync,
    R: Send,
{
    match pool() {
        Some(pool) if items.len() > 1 => {
            pool.install(|| items.par_iter().map_init(&init, &f).collect())
        }
        _ => {
            let mut state = init();
            items.iter().map(|item| f(&mut state, item)).collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::Mutex;

    #[test]
    fn map_keeps_input_order() {
        let items: Vec<u32> = (0..10_000).collect();
        let doubled = map(&items, |item| item * 2);
        assert_eq!(
            doubled,
            items.iter().map(|item| item * 2).collect::<Vec<_>>()
        );
    }

    #[test]
    fn map_handles_empty_and_single_inputs() {
        assert!(map(&[] as &[u32], |item| *item).is_empty());
        assert_eq!(map(&[7], |item| item + 1), [8]);
    }

    #[test]
    fn map_init_reuses_scratch_state_within_a_batch() {
        let items: Vec<usize> = (0..1_000).collect();
        let lengths = map_init(&items, Vec::<usize>::new, |seen, item| {
            seen.push(*item);
            seen.len()
        });
        // Every batch counts up from one, so no state is shared across
        // batches and none is rebuilt for each item.
        assert_eq!(lengths.len(), items.len());
        assert!(lengths.iter().all(|&length| length >= 1));
        assert!(lengths.iter().filter(|&&length| length == 1).count() < items.len());
    }

    #[test]
    fn work_is_spread_over_the_reported_number_of_threads() {
        let seen = Mutex::new(HashSet::new());
        let items: Vec<u32> = (0..2_000).collect();
        map(&items, |_| {
            seen.lock().unwrap().insert(std::thread::current().id());
            // Long enough that idle workers pick up part of the list.
            std::thread::sleep(std::time::Duration::from_micros(50));
        });
        let used = seen.lock().unwrap().len();
        assert!((1..=threads()).contains(&used), "{used} of {}", threads());
    }

    #[test]
    fn nested_calls_finish() {
        let rows: Vec<u32> = (0..64).collect();
        let sums = map(&rows, |row| {
            let columns: Vec<u32> = (0..64).collect();
            map(&columns, |column| row * column)
                .into_iter()
                .sum::<u32>()
        });
        assert_eq!(sums[2], 2 * (0..64).sum::<u32>());
    }

    #[test]
    fn thread_count_override_accepts_only_positive_whole_numbers() {
        assert_eq!(requested_threads(None), None);
        assert_eq!(requested_threads(Some(" 3 ")), Some(3));
        assert_eq!(requested_threads(Some("0")), None);
        assert_eq!(requested_threads(Some("many")), None);
    }
}
