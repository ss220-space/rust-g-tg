//! Job system
use std::{
    collections::hash_map::{Entry, HashMap},
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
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

const STACK_SIZE: usize = 512 * 1024;
const DEFAULT_HTTP_THREADS: usize = 16;
const DEFAULT_SQL_THREADS: usize = 10;
/// Upper bound for the SQL pool sized from the game's connection limit: every worker is a
/// thread with its own stack in a 32-bit process, and a game may allow 100 connections.
const MAX_SQL_THREADS: usize = 16;
/// Upper bound for an env override: a pool starts all its threads at once, and a failed thread
/// start panics, so a typo such as 100000 must not reach `workerpool`.
const MAX_ENV_THREADS: usize = 128;
const DEFAULT_OTHER_THREADS: usize = 16;

/// Which pool a job runs on. HTTP requests and SQL queries block on the network,
/// so each kind gets its own pool: a stalled HTTP server can't hold up queries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Http,
    Sql,
    Other,
}

/// The largest `max_threads` any SQL connection pool was opened with; sizes the SQL job pool.
static SQL_CONNECTIONS: AtomicUsize = AtomicUsize::new(0);

/// Called by `sql_connect`: a query worker beyond the connection count would only wait
/// for a free connection. Takes effect when the SQL job pool starts (its first query).
pub fn note_sql_connections(max_threads: usize) {
    SQL_CONNECTIONS.fetch_max(max_threads, Ordering::Relaxed);
}

fn env_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Http => "RUSTG_HTTP_THREADS",
        Kind::Sql => "RUSTG_SQL_THREADS",
        Kind::Other => "RUSTG_JOB_THREADS",
    }
}

/// Pool size from the env override (a positive integer, at most `MAX_ENV_THREADS`), else the SQL connection count
/// (at most `MAX_SQL_THREADS`) for `Kind::Sql`, else the default.
fn size_for(kind: Kind, env: Option<&str>, sql_connections: usize) -> usize {
    if let Some(n) = env
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
    {
        return n.min(MAX_ENV_THREADS);
    }
    match kind {
        Kind::Http => DEFAULT_HTTP_THREADS,
        Kind::Sql if sql_connections > 0 => sql_connections.min(MAX_SQL_THREADS),
        Kind::Sql => DEFAULT_SQL_THREADS,
        Kind::Other => DEFAULT_OTHER_THREADS,
    }
}

fn pool_size(kind: Kind) -> usize {
    let env = std::env::var(env_name(kind)).ok();
    size_for(
        kind,
        env.as_deref(),
        SQL_CONNECTIONS.load(Ordering::Relaxed),
    )
}

fn new_pool(threads: usize) -> Pool<ThunkWorker<Output>> {
    Builder::new()
        .thread_stack_size(STACK_SIZE)
        .num_threads(threads)
        .build()
}

/// Keeps rust_g.dll loaded until the process exits. BYOND unloads it when the world ends, and a pool
/// worker still inside its code then crashes the process (0xC0000005); pinned, the workers just end with the process.
#[cfg(windows)]
fn pin_library() {
    use std::ffi::c_void;
    use std::sync::Once;

    const GET_MODULE_HANDLE_EX_FLAG_PIN: u32 = 0x1;
    const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x4;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleExW(flags: u32, module_name: *const u16, module: *mut *mut c_void)
        -> i32;
    }

    static PINNED: Once = Once::new();
    PINNED.call_once(|| {
        let mut module = std::ptr::null_mut();
        // SAFETY: with FROM_ADDRESS, `module_name` is read as an address inside this DLL (this function),
        // and `module` is a valid place for the returned handle.
        unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                (pin_library as *const ()).cast::<u16>(),
                &mut module,
            );
        }
    });
}

#[cfg(not(windows))]
fn pin_library() {}

#[derive(Default)]
struct Jobs {
    map: HashMap<JobId, Job>,
    next_job: usize,
    pools: [Option<Pool<ThunkWorker<Output>>>; 3],
}

impl Jobs {
    fn pool(&mut self, kind: Kind) -> &Pool<ThunkWorker<Output>> {
        self.pools[kind as usize].get_or_insert_with(|| {
            pin_library();
            new_pool(pool_size(kind))
        })
    }

    fn start<F: FnOnce() -> Output + Send + 'static>(&mut self, kind: Kind, f: F) -> JobId {
        let (tx, rx) = mpsc::channel();
        self.pool(kind).execute_to(tx, Thunk::of(f));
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
/// pools while the library was being unloaded, and the Windows build then crashed (0xC0000005). A static is
/// never dropped: its idle workers stay parked until the process exits. `shutdown_workers` still joins them.
static JOBS: Mutex<Option<Jobs>> = Mutex::new(None);

/// A job that panicked never runs while the lock is held, so a poisoned lock still guards valid data.
fn jobs() -> MutexGuard<'static, Option<Jobs>> {
    JOBS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Starts a job on the pool for `Kind::Other`.
pub fn start<F: FnOnce() -> Output + Send + 'static>(f: F) -> JobId {
    start_on(Kind::Other, f)
}

/// Starts a job on the pool for `kind`; each pool starts with its first job.
pub fn start_on<F: FnOnce() -> Output + Send + 'static>(kind: Kind, f: F) -> JobId {
    jobs().get_or_insert_with(Jobs::default).start(kind, f)
}

pub fn shutdown_workers() {
    // Taken out first, so the lock is free while the pools finish their jobs.
    let taken = jobs().take();
    if let Some(taken) = taken {
        taken.pools.iter().flatten().for_each(Pool::join);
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
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    /// The tests share one `JOBS`, and some shut it down: each test that uses it holds this lock.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn serial() -> MutexGuard<'static, ()> {
        SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait_for(id: &str) -> Output {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let out = check(id);
            if out != NO_RESULTS_YET || Instant::now() > deadline {
                return out;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn check_before_any_job_reports_panicked() {
        let _serial = serial();
        shutdown_workers();
        assert_eq!(check("0"), JOB_PANICKED);
    }

    #[test]
    fn each_kind_runs_on_its_own_pool() {
        let _serial = serial();
        let http = start_on(Kind::Http, || "http".to_owned());
        let sql = start_on(Kind::Sql, || "sql".to_owned());
        let other = start(|| "other".to_owned());
        assert!(
            http != sql && sql != other && http != other,
            "two jobs share an id"
        );
        {
            let jobs = jobs();
            let pools = &jobs.as_ref().unwrap().pools;
            assert_eq!(
                pools[Kind::Http as usize].as_ref().unwrap().max_count(),
                pool_size(Kind::Http)
            );
            // The SQL size follows SQL_CONNECTIONS, which another test changes concurrently.
            assert!(pools[Kind::Sql as usize].is_some());
            assert_eq!(
                pools[Kind::Other as usize].as_ref().unwrap().max_count(),
                pool_size(Kind::Other)
            );
        }
        for (id, out) in [(other, "other"), (sql, "sql"), (http, "http")] {
            assert_eq!(wait_for(&id), out);
        }
    }

    #[test]
    fn blocked_http_jobs_do_not_delay_sql() {
        let _serial = serial();
        let (release, gate) = mpsc::channel::<()>();
        let gate = Arc::new(Mutex::new(gate));
        let blocked: Vec<JobId> = (0..pool_size(Kind::Http))
            .map(|_| {
                let gate = Arc::clone(&gate);
                start_on(Kind::Http, move || {
                    let _ = gate.lock().unwrap().recv();
                    "http".to_owned()
                })
            })
            .collect();
        let sql = start_on(Kind::Sql, || "sql".to_owned());
        assert_eq!(wait_for(&sql), "sql");
        assert_eq!(check(&blocked[0]), NO_RESULTS_YET);
        drop(release);
        for id in blocked {
            assert_eq!(wait_for(&id), "http");
        }
    }

    #[test]
    fn pool_sizes() {
        assert_eq!(size_for(Kind::Http, None, 50), DEFAULT_HTTP_THREADS);
        assert_eq!(size_for(Kind::Other, None, 50), DEFAULT_OTHER_THREADS);
        assert_eq!(size_for(Kind::Sql, None, 0), DEFAULT_SQL_THREADS);
        assert_eq!(size_for(Kind::Sql, None, 5), 5);
        assert_eq!(size_for(Kind::Sql, None, 100), MAX_SQL_THREADS);
        assert_eq!(size_for(Kind::Sql, Some("40"), 100), 40);
        assert_eq!(size_for(Kind::Sql, Some("8"), 50), 8);
        assert_eq!(size_for(Kind::Http, Some(" 4 "), 0), 4);
        assert_eq!(size_for(Kind::Other, Some("100000"), 0), MAX_ENV_THREADS);
        for bad in ["0", "-1", "x", ""] {
            assert_eq!(size_for(Kind::Http, Some(bad), 0), DEFAULT_HTTP_THREADS);
        }
        assert_eq!(env_name(Kind::Http), "RUSTG_HTTP_THREADS");
        assert_eq!(env_name(Kind::Sql), "RUSTG_SQL_THREADS");
        assert_eq!(env_name(Kind::Other), "RUSTG_JOB_THREADS");
    }

    #[test]
    fn shutdown_joins_every_pool_and_jobs_start_again() {
        let _serial = serial();
        shutdown_workers();
        let kinds = [Kind::Http, Kind::Sql, Kind::Other];
        for slow in kinds {
            let done = Arc::new(AtomicUsize::new(0));
            for kind in kinds {
                let done = Arc::clone(&done);
                start_on(kind, move || {
                    if kind == slow {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    done.fetch_add(1, Ordering::SeqCst);
                    String::new()
                });
            }
            shutdown_workers();
            assert_eq!(done.load(Ordering::SeqCst), 3, "{slow:?} pool not joined");
        }
        let id = start(|| "again".to_owned());
        assert_eq!(wait_for(&id), "again");
    }

    #[test]
    fn sql_connections_only_grow() {
        note_sql_connections(3);
        let a = SQL_CONNECTIONS.load(Ordering::Relaxed);
        note_sql_connections(1);
        assert_eq!(SQL_CONNECTIONS.load(Ordering::Relaxed), a);
        assert!(a >= 3);
    }
}
