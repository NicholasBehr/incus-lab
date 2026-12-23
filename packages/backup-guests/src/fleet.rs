//! Bound independent work and collect results in input order. A slow or
//! failed service must not prevent the remaining workers taking new jobs.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

pub fn map<'a, T: Sync, R: Send + Sync>(
    jobs: &'a [T],
    limit: usize,
    run: impl Fn(&'a T) -> R + Sync,
) -> Vec<R> {
    map_ready(jobs, limit, |job, _| Some(run(job)))
}

// A worker may defer a busy repository before starting work. Visit every
// ready job before blocking, even with a single upload worker.
pub fn map_ready<'a, T: Sync, R: Send + Sync>(
    jobs: &'a [T],
    limit: usize,
    run: impl Fn(&'a T, bool) -> Option<R> + Sync,
) -> Vec<R> {
    assert!(limit > 0);
    let next = AtomicUsize::new(0);
    let deferred = std::sync::Mutex::new(std::collections::VecDeque::new());
    let results: Vec<_> = jobs.iter().map(|_| OnceLock::new()).collect();
    let worker = || loop {
        let n = next.fetch_add(1, Ordering::Relaxed);
        let (index, retry) = if n < jobs.len() {
            (n, false)
        } else if let Some(index) = deferred.lock().unwrap().pop_front() {
            (index, true)
        } else {
            break;
        };
        if let Some(value) = run(&jobs[index], retry) {
            assert!(results[index].set(value).is_ok());
        } else {
            assert!(!retry, "cannot defer twice");
            deferred.lock().unwrap().push_back(index);
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..limit.min(jobs.len()) {
            scope.spawn(worker);
        }
        worker();
    });
    results
        .into_iter()
        .map(|r| r.into_inner().unwrap())
        .collect()
}

pub struct Progress {
    total: usize,
    start: std::time::Instant,
    state: std::sync::Mutex<Counters>,
}

#[derive(Default)]
struct Counters {
    received: std::collections::BTreeMap<String, u64>,
    finished: usize,
    failed: usize,
    last: u64,
}

impl Progress {
    pub fn new(total: usize) -> Self {
        Self {
            total,
            start: std::time::Instant::now(),
            state: Default::default(),
        }
    }

    pub fn report(&self, name: &str, bytes: u64) {
        let mut state = self.state.lock().unwrap();
        state.received.insert(name.into(), bytes);
        let now = self.start.elapsed().as_secs();
        if now >= state.last + 15 {
            self.summary(&state);
            state.last = now;
        }
    }

    fn summary(&self, state: &Counters) {
        if self.total <= 1 || state.received.is_empty() {
            return;
        }
        let mb = state.received.values().sum::<u64>() as f64 / 1e6;
        let rate = mb / self.start.elapsed().as_secs_f64().max(0.001);
        eprintln!(
            "backup: Fleet  {}/{} finished  {} failed  {mb:.1} MB received  {rate:.1} MB/s average",
            state.finished, self.total, state.failed
        );
    }

    pub fn finish(&self, name: &str, success: bool) {
        let mut state = self.state.lock().unwrap();
        state.finished += 1;
        state.failed += usize::from(!success);
        eprintln!(
            "backup: {name}  {}  ({}/{})",
            if success { "verified" } else { "failed" },
            state.finished,
            self.total
        );
        if state.finished == self.total {
            self.summary(&state);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn busy_jobs_do_not_block_ready_repositories() {
        let order = std::sync::Mutex::new(Vec::new());
        let results = map_ready(&[0, 1, 2], 1, |&n, retry| {
            order.lock().unwrap().push(n);
            (n != 0 || retry).then_some(n)
        });
        assert_eq!(results, [0, 1, 2]);
        assert_eq!(order.into_inner().unwrap(), [0, 1, 2, 0]);
    }

    #[test]
    fn bounded_workers_preserve_order_and_continue_after_errors() {
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let barrier = std::sync::Barrier::new(2);
        let rows = map(&[0, 1, 2, 3, 4], 2, |&i| {
            peak.fetch_max(active.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            if i < 2 {
                barrier.wait();
            }
            active.fetch_sub(1, Ordering::SeqCst);
            if i == 1 {
                Err(i)
            } else {
                Ok(i)
            }
        });
        assert_eq!(rows, [Ok(0), Err(1), Ok(2), Ok(3), Ok(4)]);
        assert_eq!(peak.into_inner(), 2);
        assert!(map::<usize, usize>(&[], 4, |_| unreachable!()).is_empty());
    }
}
