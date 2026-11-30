//! Job system
use std::{
    collections::hash_map::{Entry, HashMap},
    sync::{Mutex, MutexGuard, PoisonError, mpsc},
};
use workerpool::Builder;
use workerpool::Pool;
use workerpool::thunk::{Thunk, ThunkWorker};

struct Job {
    rx: mpsc::Receiver<Output>,
}

type Output = String;
type JobId = String;

const NO_RESULTS_YET: &str = "NO RESULTS YET";
const NO_SUCH_JOB: &str = "NO SUCH JOB";
const JOB_PANICKED: &str = "JOB PANICKED";

struct Jobs {
    map: HashMap<JobId, Job>,
    next_job: usize,
    pool: Pool<ThunkWorker<Output>>,
}

impl Jobs {
    fn start<F: FnOnce() -> Output + Send + 'static>(&mut self, f: F) -> JobId {
        let (tx, rx) = mpsc::channel();
        self.pool.execute_to(tx, Thunk::of(f));
        let id = self.next_job.to_string();
        self.next_job += 1;
        self.map.insert(id.clone(), Job { rx });
        id
    }

    fn check(&mut self, id: &str) -> Output {
        let entry = match self.map.entry(id.to_owned()) {
            Entry::Occupied(occupied) => occupied,
            Entry::Vacant(_) => return NO_SUCH_JOB.to_owned(),
        };
        let result = match entry.get().rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Disconnected) => JOB_PANICKED.to_owned(),
            Err(mpsc::TryRecvError::Empty) => return NO_RESULTS_YET.to_owned(),
        };
        let _ = entry.remove();
        result
    }
}

/// A static, not a `thread_local!`: the thread-local's destructor ran when the game ended and dropped the
/// pool while the library was being unloaded, and the Windows build then crashed (0xC0000005). A static is
/// never dropped: its idle workers stay parked until the process exits. `shutdown_workers` still joins them.
static JOBS: Mutex<Option<Jobs>> = Mutex::new(None);

/// A job that panicked never runs while the lock is held, so a poisoned lock still guards valid data.
fn jobs() -> MutexGuard<'static, Option<Jobs>> {
    JOBS.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn start<F: FnOnce() -> Output + Send + 'static>(f: F) -> JobId {
    jobs()
        .get_or_insert_with(|| Jobs {
            map: Default::default(),
            next_job: 0,
            pool: Builder::new()
                .thread_stack_size(512 * 1024)
                .num_threads(64)
                .build(),
        })
        .start(f)
}

pub fn shutdown_workers() {
    // Taken out first, so the lock is free while the pool finishes its jobs.
    let taken = jobs().take();
    if let Some(taken) = taken {
        taken.pool.join();
    }
}

pub fn check(id: &str) -> String {
    match jobs().as_mut() {
        Some(jobs) => jobs.check(id),
        None => JOB_PANICKED.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests share one `JOBS`, and one shuts it down: each test holds this lock.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn serial() -> MutexGuard<'static, ()> {
        SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Polls a job until it has a result, for up to 5 seconds.
    fn wait(id: &str) -> String {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut out = check(id);
        while out == NO_RESULTS_YET && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
            out = check(id);
        }
        out
    }

    #[test]
    fn check_before_any_job_reports_panicked() {
        let _serial = serial();
        shutdown_workers();
        assert_eq!(check("0"), JOB_PANICKED);
    }

    #[test]
    fn pool_has_64_workers() {
        let _serial = serial();
        let id = start(String::new);
        assert_eq!(jobs().as_ref().unwrap().pool.max_count(), 64);
        assert_ne!(check(&id), JOB_PANICKED);
    }

    #[test]
    fn shutdown_waits_for_running_jobs_and_jobs_start_again() {
        let _serial = serial();
        let (tx, rx) = mpsc::channel();
        start(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            tx.send(()).unwrap();
            String::new()
        });
        shutdown_workers();
        assert!(
            rx.try_recv().is_ok(),
            "shutdown_workers returned before the running job finished"
        );
        assert!(jobs().is_none());
        let id = start(|| "again".to_owned());
        assert_eq!(wait(&id), "again");
    }

    #[test]
    fn two_jobs_get_their_own_ids_and_results() {
        let _serial = serial();
        let first = start(|| "first".to_owned());
        let second = start(|| "second".to_owned());
        assert_ne!(first, second);
        assert_eq!(wait(&second), "second");
        assert_eq!(wait(&first), "first");
    }
}
