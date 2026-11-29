#![allow(clippy::missing_const_for_thread_local)]
//! Job system
use std::{
    collections::hash_map::{Entry, HashMap},
    sync::{mpsc, Mutex},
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

// probe: a static is never dropped when the library unloads, unlike a thread_local
static JOBS: Mutex<Option<Jobs>> = Mutex::new(None);

pub fn start<F: FnOnce() -> Output + Send + 'static>(f: F) -> JobId {
    {
        let mut option = JOBS.lock().unwrap();
        if option.is_none() {
            *option = Some(Jobs {
                map: Default::default(),
                next_job: 0,
                pool: Builder::new()
                    .thread_stack_size(512 * 1024)
                    .num_threads(64)
                    .build(),
            });
        }

        option.as_mut().unwrap().start(f)
    }
}

pub fn shutdown_workers() {
    let jobs = JOBS.lock().unwrap().take();
    if let Some(jobs) = jobs {
        jobs.pool.join();
    }
}

pub fn check(id: &str) -> String {
    if let Some(jobs) = JOBS.lock().unwrap().as_mut() {
        jobs.check(id)
    } else {
        JOB_PANICKED.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "probe: the static is shared between test threads"]
    fn check_before_any_job_reports_panicked() {
        assert_eq!(check("0"), JOB_PANICKED);
    }

    #[test]
    fn pool_has_64_workers() {
        let id = start(String::new);
        assert_eq!(JOBS.lock().unwrap().as_ref().unwrap().pool.max_count(), 64);
        assert_ne!(check(&id), JOB_PANICKED);
    }
}
