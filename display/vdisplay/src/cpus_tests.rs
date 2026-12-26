use super::*;
use std::collections::BTreeMap;

/// A process of a few threads: each thread's set, a kernel that refuses some sets.
struct Fake {
    tids: Mutex<Vec<i32>>,
    sets: Mutex<BTreeMap<i32, Vec<u32>>>,
    /// The cores the kernel takes (a set with none of them is EINVAL, as for offline cores).
    online: Vec<u32>,
    /// A thread that ended mid-walk (ESRCH).
    gone: Option<i32>,
    /// The thread list cannot be read.
    unlisted: bool,
    /// The process's set cannot be read.
    unreadable: bool,
}

impl Fake {
    fn new(start: &[u32]) -> Self {
        Self {
            tids: Mutex::new(vec![1, 2, 3]),
            sets: Mutex::new((1..=3).map(|t| (t, start.to_vec())).collect()),
            online: vec![0, 1, 2, 3],
            gone: None,
            unlisted: false,
            unreadable: false,
        }
    }

    fn of(&self, tid: i32) -> Vec<u32> {
        self.sets.lock().unwrap()[&tid].clone()
    }

    fn all(&self) -> Vec<Vec<u32>> {
        self.sets.lock().unwrap().values().cloned().collect()
    }

    /// A thread made by thread `from`: it inherits its set.
    fn spawn(&self, tid: i32, from: i32) {
        let set = self.of(from);
        self.tids.lock().unwrap().push(tid);
        self.sets.lock().unwrap().insert(tid, set);
    }
}

impl Tasks for Fake {
    fn tids(&self) -> io::Result<Vec<i32>> {
        if self.unlisted {
            return Err(io::Error::from_raw_os_error(libc::EACCES));
        }
        Ok(self.tids.lock().unwrap().clone())
    }

    fn set(&self, tid: i32, cpus: &[u32]) -> io::Result<()> {
        if Some(tid) == self.gone {
            return Err(io::Error::from_raw_os_error(libc::ESRCH));
        }
        if !cpus.iter().any(|c| self.online.contains(c)) {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let mut on: Vec<u32> = cpus
            .iter()
            .copied()
            .filter(|c| self.online.contains(c))
            .collect();
        on.sort();
        self.sets.lock().unwrap().insert(tid, on);
        Ok(())
    }

    fn get(&self) -> io::Result<Vec<u32>> {
        if self.unreadable {
            return Err(io::Error::from_raw_os_error(libc::EPERM));
        }
        Ok(self.of(1))
    }
}

fn affinity(f: Fake) -> (Arc<Fake>, Affinity) {
    let f = Arc::new(f);
    (f.clone(), Affinity::new(f))
}

#[test]
fn the_target_is_the_configs_else_the_start_set() {
    assert_eq!(target(Some(&[0, 1]), Some(&[0, 1, 2, 3])), Some(vec![0, 1]));
    assert_eq!(target(None, Some(&[0, 1, 2])), Some(vec![0, 1, 2]));
    assert_eq!(target(Some(&[3]), None), Some(vec![3]));
    assert_eq!(target(None, None), None);
}

#[test]
fn every_thread_is_put_on_the_configs_set_and_a_new_one_on_the_next_pass() {
    let (f, a) = affinity(Fake::new(&[0, 1, 2, 3]));
    assert_eq!(a.status(), (Some(vec![0, 1, 2, 3]), None));
    // null at start: every thread already on the start set, nothing to log
    assert_eq!(a.pass(None), vec![]);
    assert_eq!(
        a.pass(Some(&[0, 1])),
        vec![Log::Info("cpus: 0-3 -> 0-1 (3 threads)".into())]
    );
    assert_eq!(f.all(), vec![vec![0, 1]; 3]);
    assert_eq!(a.status(), (Some(vec![0, 1]), None));
    // a thread the NDI library made from a thread not yet moved has the old set until the next
    // pass, which moves it and logs nothing (the set did not change)
    f.sets.lock().unwrap().insert(3, vec![0, 1, 2, 3]);
    f.spawn(4, 3);
    assert_eq!(f.of(4), [0, 1, 2, 3]);
    assert_eq!(a.pass(Some(&[0, 1])), vec![]);
    assert_eq!(f.all(), vec![vec![0, 1]; 4]);
    // null goes back to the start set
    assert_eq!(
        a.pass(None),
        vec![Log::Info("cpus: 0-1 -> 0-3 (4 threads)".into())]
    );
    assert_eq!(f.all(), vec![vec![0, 1, 2, 3]; 4]);
}

#[test]
fn a_refused_set_keeps_the_previous_one_until_a_good_one_clears_it() {
    let (f, a) = affinity(Fake::new(&[0, 1, 2, 3]));
    a.apply(Some(&[0, 1]));
    // only offline cores: the kernel refuses it, the threads stay where they were
    let logged = a.pass(Some(&[6, 7]));
    assert_eq!(f.all(), vec![vec![0, 1]; 3]);
    let (cpus, error) = a.status();
    assert_eq!(cpus, Some(vec![0, 1]));
    let error = error.expect("the refusal is in the status");
    assert!(error.starts_with("cpus 6-7 refused (thread 1: "), "{error}");
    assert!(error.ends_with("), staying on 0-1"), "{error}");
    assert_eq!(logged, vec![Log::Warn(error.clone())]);
    // the next passes of the same refused set log nothing, keep the error and keep a new
    // thread on the set in force (never the refused one tried again)
    f.sets.lock().unwrap().insert(2, vec![0, 1, 2, 3]);
    f.spawn(4, 2);
    assert_eq!(a.pass(Some(&[6, 7])), vec![]);
    assert_eq!(a.status().1, Some(error.clone()));
    assert_eq!(f.all(), vec![vec![0, 1]; 4]);
    // another set that applies clears it, and says so
    assert_eq!(
        a.pass(Some(&[2])),
        vec![
            Log::Info("cpus: 0-1 -> 2 (4 threads)".into()),
            Log::Info(format!(
                "cpus: applied; the earlier refusal is over ({error})"
            )),
        ]
    );
    assert_eq!(f.all(), vec![vec![2]; 4]);
    assert_eq!(a.status(), (Some(vec![2]), None));
    // the refused set named again is tried again (a core may be online now)
    assert!(matches!(&a.pass(Some(&[6, 7]))[..], [Log::Warn(_)]));
    assert_eq!(a.pass(Some(&[0])).len(), 2);
}

#[test]
fn a_walk_refused_midway_puts_the_moved_threads_back() {
    // a thread whose set the kernel refuses after the first two moved (EINVAL for thread 3)
    struct Midway(Fake);
    impl Tasks for Midway {
        fn tids(&self) -> io::Result<Vec<i32>> {
            self.0.tids()
        }
        fn set(&self, tid: i32, cpus: &[u32]) -> io::Result<()> {
            if tid == 3 && cpus == [1] {
                return Err(io::Error::from_raw_os_error(libc::EINVAL));
            }
            self.0.set(tid, cpus)
        }
        fn get(&self) -> io::Result<Vec<u32>> {
            self.0.get()
        }
    }
    let f = Arc::new(Midway(Fake::new(&[0, 1, 2, 3])));
    let a = Affinity::new(f.clone());
    a.apply(Some(&[1]));
    assert_eq!(f.0.all(), vec![vec![0, 1, 2, 3]; 3]);
    assert!(a.status().1.unwrap().contains("thread 3: "));
    // never tried again on the next pass: threads 1 and 2 are not moved to 1 and back
    struct Counting(Midway, std::sync::atomic::AtomicUsize);
    impl Tasks for Counting {
        fn tids(&self) -> io::Result<Vec<i32>> {
            self.0.tids()
        }
        fn set(&self, tid: i32, cpus: &[u32]) -> io::Result<()> {
            if cpus == [1] {
                self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            self.0.set(tid, cpus)
        }
        fn get(&self) -> io::Result<Vec<u32>> {
            self.0.get()
        }
    }
    let c = Arc::new(Counting(
        Midway(Fake::new(&[0, 1, 2, 3])),
        Default::default(),
    ));
    let a = Affinity::new(c.clone());
    assert_eq!(a.pass(Some(&[1])).len(), 1);
    let tries = c.1.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(tries, 3, "threads 1, 2, then 3 refused");
    assert_eq!(a.pass(Some(&[1])), vec![]);
    assert_eq!(c.1.load(std::sync::atomic::Ordering::Relaxed), tries);
    assert_eq!(c.0 .0.all(), vec![vec![0, 1, 2, 3]; 3]);
}

#[test]
fn a_thread_that_ended_mid_walk_is_skipped() {
    let mut fake = Fake::new(&[0, 1, 2, 3]);
    fake.gone = Some(2);
    let f = Arc::new(fake);
    assert_eq!(set_all(&*f, &[3]), Ok(2));
    assert_eq!(
        (f.of(1), f.of(2), f.of(3)),
        (vec![3], vec![0, 1, 2, 3], vec![3])
    );
    let a = Affinity::new(f.clone());
    a.apply(Some(&[3]));
    assert_eq!(a.status(), (Some(vec![3]), None));
}

#[test]
fn an_unlisted_process_is_an_error_and_an_unreadable_start_applies_nothing_for_null() {
    let mut fake = Fake::new(&[0, 1]);
    fake.unlisted = true;
    let (_, a) = affinity(fake);
    a.apply(Some(&[0]));
    let e = a.status().1.unwrap();
    assert!(
        e.starts_with("cpus 0 refused (listing the threads: "),
        "{e}"
    );
    // putting the threads back failed the same way: one error, logged once
    assert!(
        e.ends_with(
            "staying on 0-1; putting the threads back failed: listing the threads: \
             Permission denied (os error 13)"
        ),
        "{e}"
    );
    assert_eq!(a.pass(Some(&[0])), vec![]);
    let mut fake = Fake::new(&[0, 1, 2]);
    fake.unreadable = true;
    let (f, a) = affinity(fake);
    a.apply(None);
    assert_eq!(f.all(), vec![vec![0, 1, 2]; 3], "nothing to apply");
    assert_eq!(a.status(), (None, None));
    // a refusal then names the unknown set it stays on
    a.apply(Some(&[9]));
    assert!(a.status().1.unwrap().ends_with("staying on an unknown set"));
    a.apply(Some(&[1]));
    assert_eq!(f.all(), vec![vec![1]; 3]);
}

#[tokio::test(start_paused = true)]
async fn each_applied_config_and_every_five_seconds_apply_the_set() {
    let (f, a) = affinity(Fake::new(&[0, 1, 2, 3]));
    let (tx, rx) = watch::channel(Config {
        cpus: Some(vec![0, 1]),
        ..Config::default()
    });
    let task = tokio::spawn(Arc::new(a).follow(rx));
    // the first pass is at once
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(f.all(), vec![vec![0, 1]; 3]);
    // a config the API applies is applied at once
    tx.send_replace(Config {
        cpus: Some(vec![3]),
        ..Config::default()
    });
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(f.all(), vec![vec![3]; 3]);
    // a thread made off the set is caught within REAPPLY
    f.sets.lock().unwrap().insert(2, vec![0, 1, 2, 3]);
    f.spawn(4, 2);
    tokio::time::sleep(REAPPLY - Duration::from_millis(10)).await;
    assert_eq!(f.of(4), [0, 1, 2, 3]);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(f.all(), vec![vec![3]; 4]);
    // the sender gone, the task ends
    drop(tx);
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("follow ends with its sender")
        .unwrap();
}

/// A thread's set read straight from the kernel, beside `Proc` (which it checks).
fn raw_set(tid: i32) -> Vec<u32> {
    // SAFETY: a zeroed cpu_set_t, filled by the kernel for that thread
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::sched_getaffinity(tid, std::mem::size_of_val(&set), &mut set) };
    assert_eq!(rc, 0, "{}", io::Error::last_os_error());
    (0..libc::CPU_SETSIZE as usize)
        // SAFETY: c runs inside the set's size
        .filter(|&c| unsafe { libc::CPU_ISSET(c, &set) })
        .map(|c| c as u32)
        .collect()
}

/// The real syscalls on this process (nextest runs each test in its own process): every thread
/// goes to one core it may use and back.
#[test]
fn the_process_moves_to_one_allowed_core_and_back() {
    let start = Proc.get().unwrap();
    assert!(!start.is_empty());
    assert_eq!(start, raw_set(std::process::id() as i32));
    let (tx, rx) = std::sync::mpsc::channel();
    let helper = std::thread::spawn(move || {
        // SAFETY: gettid has no preconditions
        tx.send(unsafe { libc::gettid() }).unwrap();
        std::thread::park();
    });
    let helper_tid = rx.recv().unwrap();
    let tids = Proc.tids().unwrap();
    assert!(tids.len() >= 2, "{tids:?}");
    assert!(tids.contains(&(std::process::id() as i32)));
    let one = *start.last().unwrap();
    // every thread back on the start set, also when an assertion fails (under plain cargo
    // test the other tests' threads share this process)
    struct Back(Vec<u32>);
    impl Drop for Back {
        fn drop(&mut self) {
            let _ = set_all(&Proc, &self.0);
        }
    }
    let _back = Back(start.clone());
    let a = Affinity::new(Arc::new(Proc));
    a.apply(Some(&[one]));
    assert_eq!(a.status(), (Some(vec![one]), None));
    // the helper thread was moved too, and the main thread (the kernel's own view of each)
    assert!(tids.contains(&helper_tid));
    assert_eq!(raw_set(helper_tid), [one]);
    assert_eq!(raw_set(std::process::id() as i32), [one]);
    // a core past the set size and a set of no usable core are refused, the process stays
    assert_eq!(
        Proc.set(0, &[libc::CPU_SETSIZE as u32])
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EINVAL)
    );
    a.apply(Some(&[1023]));
    let (cpus, error) = a.status();
    assert_eq!(cpus, Some(vec![one]));
    assert!(error.unwrap().starts_with("cpus 1023 refused"));
    a.apply(None);
    assert_eq!(Proc.get().unwrap(), start);
    assert_eq!(a.status().1, None);
    helper.thread().unpark();
    helper.join().unwrap();
}
