//! A small worker pool: items in, results out, results handled on the
//! calling thread.

use std::ops::ControlFlow;
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::thread;

/// Apply `work` to every item on `jobs` threads and pass each result to
/// `sink` on the calling thread. `sink` can stop the run early by returning
/// `Break`; work already started is finished and discarded.
///
/// With one job everything runs on the calling thread and results arrive in
/// input order. With more, they arrive as they complete.
pub fn run<T, R, I, W, S>(jobs: usize, items: I, work: W, mut sink: S)
where
    T: Send,
    R: Send,
    I: Iterator<Item = T> + Send,
    W: Fn(T) -> R + Sync,
    S: FnMut(R) -> ControlFlow<()>,
{
    if jobs <= 1 {
        for item in items {
            if sink(work(item)).is_break() {
                break;
            }
        }
        return;
    }

    thread::scope(|scope| {
        let (item_tx, item_rx) = sync_channel::<T>(jobs * 2);
        let (result_tx, result_rx) = sync_channel::<R>(jobs * 2);
        // The workers own the receiving end between them: once the last
        // worker exits the feeder's `send` fails and it stops too.
        let item_rx = Arc::new(Mutex::new(item_rx));

        scope.spawn(move || {
            for item in items {
                if item_tx.send(item).is_err() {
                    break;
                }
            }
        });

        for _ in 0..jobs {
            let item_rx = Arc::clone(&item_rx);
            let result_tx = result_tx.clone();
            let work = &work;
            scope.spawn(move || loop {
                let next = item_rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                let Ok(item) = next else { break };
                if result_tx.send(work(item)).is_err() {
                    break;
                }
            });
        }
        drop(item_rx);
        drop(result_tx);

        for result in result_rx.iter() {
            if sink(result).is_break() {
                break;
            }
        }
        // Dropping the receiver makes the workers' sends fail, which winds
        // everything down before the scope joins.
        drop(result_rx);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_job_keeps_order() {
        let mut seen = Vec::new();
        run(
            1,
            0..100,
            |n| n * 2,
            |n| {
                seen.push(n);
                ControlFlow::Continue(())
            },
        );
        assert_eq!(seen, (0..100).map(|n| n * 2).collect::<Vec<_>>());
    }

    #[test]
    fn many_jobs_deliver_everything() {
        let mut seen = Vec::new();
        run(
            8,
            0..1000,
            |n| n + 1,
            |n| {
                seen.push(n);
                ControlFlow::Continue(())
            },
        );
        seen.sort_unstable();
        assert_eq!(seen, (1..=1000).collect::<Vec<_>>());
    }

    #[test]
    fn stops_early_without_hanging() {
        for jobs in [1, 4] {
            let mut count = 0;
            // An endless input: only an early stop lets this return.
            run(
                jobs,
                0u64..,
                |n| n,
                |_| {
                    count += 1;
                    if count == 10 {
                        ControlFlow::Break(())
                    } else {
                        ControlFlow::Continue(())
                    }
                },
            );
            assert_eq!(count, 10);
        }
    }
}
