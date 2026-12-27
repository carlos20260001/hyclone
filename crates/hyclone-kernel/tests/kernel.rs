//! Ports, semaphores, ids and the worker pool, with the status codes guests
//! see, as the C++ server returns them.

use std::{
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use hyclone_kernel::{
    IdTable, Message, Port, Semaphore, Status, TeamId, ThreadId, Timeout, Workers,
};

const SHORT: Duration = Duration::from_millis(50);

fn message(code: i32, data: &[u8]) -> Message {
    Message {
        code,
        data: data.to_vec(),
        ..Message::default()
    }
}

#[test]
fn timeouts_from_guest_values() {
    assert_eq!(Timeout::relative_micros(0), Timeout::Immediate);
    assert_eq!(
        Timeout::relative_micros(haiku_abi::B_INFINITE_TIMEOUT),
        Timeout::Never
    );
    assert_eq!(Timeout::relative_micros(-5), Timeout::After(Duration::ZERO));
    assert_eq!(
        Timeout::relative_micros(1500),
        Timeout::After(Duration::from_micros(1500))
    );
}

#[test]
fn absolute_timeouts_from_guest_values() {
    let now = 1_000_000;
    assert_eq!(
        Timeout::absolute_micros(haiku_abi::B_INFINITE_TIMEOUT, now),
        Timeout::Never
    );
    // Past or present: no wait, and B_TIMED_OUT rather than B_WOULD_BLOCK.
    assert_eq!(
        Timeout::absolute_micros(now, now),
        Timeout::After(Duration::ZERO)
    );
    assert_eq!(
        Timeout::absolute_micros(5, now),
        Timeout::After(Duration::ZERO)
    );
    assert_eq!(
        Timeout::absolute_micros(i64::MIN, now),
        Timeout::After(Duration::ZERO)
    );
    assert_eq!(
        Timeout::absolute_micros(now + 2500, now),
        Timeout::After(Duration::from_micros(2500))
    );
    // Too far to represent: forever, as the C++ server's infinite test.
    assert_eq!(Timeout::absolute_micros(i64::MAX - 1, -now), Timeout::Never);
}

#[test]
fn port_capacity_is_checked() {
    assert_eq!(Port::new(1, 0, "p").err(), Some(Status::BAD_VALUE));
    assert_eq!(Port::new(1, 4097, "p").err(), Some(Status::BAD_VALUE));
    assert!(Port::new(1, 4096, "p").is_ok());
}

#[test]
fn port_names_are_cut_to_31_bytes() {
    let port = Port::new(1, 1, "x".repeat(40)).unwrap();
    assert_eq!(port.name().len(), 31);
    // Bytes, as `strncpy` cuts them: the last character may be split.
    let port = Port::new(1, 1, "é".repeat(20)).unwrap();
    assert_eq!(port.name(), &"é".repeat(20).as_bytes()[..31]);
    // Up to the first NUL, and any bytes at all.
    let port = Port::new(1, 1, b"ab\0cd").unwrap();
    assert_eq!(port.name(), b"ab");
    let port = Port::new(1, 1, [0xff, 0xfe]).unwrap();
    assert_eq!(port.name(), [0xff, 0xfe]);
}

#[test]
fn port_messages_are_fifo_and_counted() {
    let workers = Workers::new(4);
    let port = Arc::new(Port::new(7, 3, "fifo").unwrap());
    for code in 1..=3 {
        port.write(
            message(code, &[u8::try_from(code).unwrap(); 4]),
            Timeout::Immediate,
            &workers,
        )
        .unwrap();
    }
    assert_eq!(
        port.write(message(4, b""), Timeout::Immediate, &workers),
        Err(Status::WOULD_BLOCK)
    );

    let info = port.message_info(Timeout::Immediate, &workers).unwrap();
    assert_eq!(info.size, 4);
    assert_eq!(
        port.info().queue_count,
        3,
        "message_info does not take the message"
    );

    for code in 1..=3 {
        let read = port.read(Timeout::Immediate, &workers).unwrap();
        assert_eq!(
            (read.code, read.data.as_slice()),
            (code, &[u8::try_from(code).unwrap(); 4][..])
        );
    }
    let info = port.info();
    assert_eq!(
        (info.queue_count, info.total_count, info.team, info.capacity),
        (0, 3, 7, 3)
    );
    assert_eq!(
        port.read(Timeout::Immediate, &workers).err(),
        Some(Status::WOULD_BLOCK)
    );
}

#[test]
fn port_timeouts() {
    let workers = Workers::new(4);
    let port = Arc::new(Port::new(1, 1, "t").unwrap());
    let start = Instant::now();
    assert_eq!(
        port.read(Timeout::After(SHORT), &workers).err(),
        Some(Status::TIMED_OUT)
    );
    assert!(start.elapsed() >= SHORT);

    port.write(message(1, b"a"), Timeout::Immediate, &workers)
        .unwrap();
    assert_eq!(
        port.write(message(2, b"b"), Timeout::After(SHORT), &workers),
        Err(Status::TIMED_OUT)
    );
    // A negative guest timeout waits for no time and reports a timeout.
    assert_eq!(
        port.write(message(2, b"b"), Timeout::relative_micros(-1), &workers),
        Err(Status::TIMED_OUT)
    );
}

#[test]
fn blocked_reader_and_writer_wake() {
    let workers = Workers::new(4);
    let port = Arc::new(Port::new(1, 1, "w").unwrap());

    let reader = {
        let (port, workers) = (Arc::clone(&port), workers.clone());
        thread::spawn(move || port.read(Timeout::Never, &workers))
    };
    thread::sleep(SHORT);
    port.write(message(9, b"hi"), Timeout::Immediate, &workers)
        .unwrap();
    assert_eq!(reader.join().unwrap().unwrap().code, 9);

    port.write(message(1, b""), Timeout::Immediate, &workers)
        .unwrap();
    let writer = {
        let (port, workers) = (Arc::clone(&port), workers.clone());
        thread::spawn(move || port.write(message(2, b""), Timeout::Never, &workers))
    };
    thread::sleep(SHORT);
    assert_eq!(port.read(Timeout::Immediate, &workers).unwrap().code, 1);
    assert_eq!(writer.join().unwrap(), Ok(()));
    assert_eq!(port.read(Timeout::Immediate, &workers).unwrap().code, 2);
}

/// A reserved place counts against the capacity until it is filled or
/// given back (port.cpp:writev_port_etc: `write_count--` before the copy,
/// `write_count++` on its error path), and a writer waiting for room gets
/// the place a dropped slot gives back.
#[test]
fn a_reserved_place_is_held_until_filled_or_dropped() {
    let workers = Workers::new(4);
    let port = Arc::new(Port::new(1, 1, "r").unwrap());
    let slot = port.reserve(Timeout::Immediate, &workers).unwrap();
    assert_eq!(
        port.reserve(Timeout::Immediate, &workers).err(),
        Some(Status::WOULD_BLOCK)
    );
    assert_eq!(port.info().queue_count, 0);
    // A copy that failed: the place is free again.
    drop(slot);
    let slot = port.reserve(Timeout::Immediate, &workers).unwrap();
    slot.fill(message(3, b"x")).unwrap();
    assert_eq!(port.info().queue_count, 1);

    // Closed while a writer copies: its message is refused.
    let other = Arc::new(Port::new(1, 2, "c").unwrap());
    let slot = other.reserve(Timeout::Immediate, &workers).unwrap();
    other.close().unwrap();
    assert_eq!(slot.fill(message(4, b"y")), Err(Status::BAD_PORT_ID));
    assert_eq!(other.info().queue_count, 0);
}

#[test]
fn closed_port_keeps_its_messages() {
    let workers = Workers::new(4);
    let port = Arc::new(Port::new(1, 4, "c").unwrap());
    port.write(message(1, b"x"), Timeout::Immediate, &workers)
        .unwrap();
    port.close().unwrap();
    // Closing again succeeds, as `port.cpp:close_port` does.
    assert_eq!(port.close(), Ok(()));
    assert_eq!(port.info().capacity, 0);
    assert_eq!(
        port.write(message(2, b""), Timeout::Immediate, &workers),
        Err(Status::BAD_PORT_ID)
    );
    assert_eq!(port.buffer_size(Timeout::Immediate, &workers), Ok(1));
    assert_eq!(port.read(Timeout::Immediate, &workers).unwrap().code, 1);
    // Closed and empty: every read fails at once, whatever its timeout
    // (`port.cpp:read_port_etc`, `_get_port_message_info_etc`).
    for timeout in [Timeout::Immediate, Timeout::After(SHORT), Timeout::Never] {
        assert_eq!(
            port.read(timeout, &workers).err(),
            Some(Status::BAD_PORT_ID)
        );
        assert_eq!(
            port.buffer_size(timeout, &workers),
            Err(Status::BAD_PORT_ID)
        );
    }
}

#[test]
fn closing_a_port_wakes_its_readers() {
    let workers = Workers::new(4);
    let port = Arc::new(Port::new(1, 1, "c").unwrap());
    let reader = {
        let (port, workers) = (Arc::clone(&port), workers.clone());
        thread::spawn(move || workers.run(|| port.read(Timeout::Never, &workers)))
    };
    let looker = {
        let (port, workers) = (Arc::clone(&port), workers.clone());
        thread::spawn(move || workers.run(|| port.buffer_size(Timeout::Never, &workers)))
    };
    thread::sleep(SHORT);
    port.close().unwrap();
    assert_eq!(reader.join().unwrap().err(), Some(Status::BAD_PORT_ID));
    assert_eq!(looker.join().unwrap(), Err(Status::BAD_PORT_ID));
}

#[test]
fn deleting_a_port_wakes_its_waiters() {
    let workers = Workers::new(4);
    let port = Arc::new(Port::new(1, 1, "d").unwrap());
    let reader = {
        let (port, workers) = (Arc::clone(&port), workers.clone());
        thread::spawn(move || port.read(Timeout::Never, &workers))
    };
    thread::sleep(SHORT);
    port.delete();
    assert_eq!(reader.join().unwrap().err(), Some(Status::BAD_PORT_ID));
}

#[test]
fn a_blocked_call_gives_its_worker_slot_back() {
    // One slot: without giving it back, the writer could never run and the
    // reader would wait forever.
    let workers = Workers::new(1);
    let port = Arc::new(Port::new(1, 1, "slot").unwrap());
    let (done, finished) = mpsc::channel();

    let reader = {
        let (port, w, done) = (Arc::clone(&port), workers.clone(), done.clone());
        workers
            .spawn(move || {
                let result = port.read(Timeout::Never, &w);
                done.send(result.map(|m| m.code)).unwrap();
            })
            .unwrap()
    };
    thread::sleep(SHORT);
    assert_eq!(workers.free(), 1, "the blocked reader gave its slot back");
    let writer = {
        let (port, w) = (Arc::clone(&port), workers.clone());
        workers
            .spawn(move || port.write(message(5, b""), Timeout::Never, &w).unwrap())
            .unwrap()
    };
    assert_eq!(
        finished.recv_timeout(Duration::from_secs(5)).unwrap(),
        Ok(5)
    );
    reader.join().unwrap();
    writer.join().unwrap();
    assert_eq!(workers.free(), 1);
}

#[test]
fn semaphore_counts() {
    let workers = Workers::new(4);
    assert_eq!(Semaphore::new(1, -1, "s").err(), Some(Status::BAD_VALUE));
    let sem = Arc::new(Semaphore::new(3, 2, "s").unwrap());
    sem.acquire(2, Timeout::Immediate, &workers).unwrap();
    assert_eq!(sem.count(), 0);
    assert_eq!(
        sem.acquire(1, Timeout::Immediate, &workers),
        Err(Status::WOULD_BLOCK)
    );
    assert_eq!(
        sem.acquire(0, Timeout::Immediate, &workers),
        Err(Status::BAD_VALUE)
    );
    sem.release(3).unwrap();
    sem.acquire(3, Timeout::Immediate, &workers).unwrap();
    assert_eq!(sem.release(0), Err(Status::BAD_VALUE));
    assert_eq!(sem.info().team, 3);
}

#[test]
fn semaphore_waits_and_times_out() {
    let workers = Workers::new(4);
    let sem = Arc::new(Semaphore::new(1, 0, "w").unwrap());
    assert_eq!(
        sem.acquire(1, Timeout::After(SHORT), &workers),
        Err(Status::TIMED_OUT)
    );

    let waiter = {
        let (sem, workers) = (Arc::clone(&sem), workers.clone());
        thread::spawn(move || sem.acquire(2, Timeout::Never, &workers))
    };
    thread::sleep(SHORT);
    assert_eq!(sem.waiting(), 1);
    // Minus what the waiter wants (`sem.cpp:get_sem_count`).
    assert_eq!(sem.count(), -2);
    sem.release(1).unwrap();
    assert_eq!(sem.count(), -1);
    thread::sleep(SHORT);
    assert_eq!(
        sem.waiting(),
        1,
        "one unit is not enough for an acquire of two"
    );
    sem.release(1).unwrap();
    assert_eq!(waiter.join().unwrap(), Ok(()));
    assert_eq!(sem.count(), 0);
}

/// Spawns a thread waiting for `count` units of `sem`, and waits until it
/// is queued.
fn queue_waiter(
    sem: &Arc<Semaphore>,
    workers: &Workers,
    count: i32,
) -> thread::JoinHandle<Result<(), Status>> {
    let before = sem.waiting();
    let waiter = {
        let (sem, workers) = (Arc::clone(sem), workers.clone());
        thread::spawn(move || workers.run(|| sem.acquire(count, Timeout::Never, &workers)))
    };
    while sem.waiting() == before {
        thread::sleep(Duration::from_millis(1));
    }
    waiter
}

/// The system's `sem_acquire_test1`: with one unit, a waiter for 2 queued
/// first holds up a later waiter for 1 (`sem.cpp:switch_sem_etc`), the
/// count reports what they wait for, and when the first gives up its
/// place the unit goes to the next in order (`remove_thread_from_sem`).
#[test]
fn semaphore_waiters_are_served_in_order() {
    let workers = Workers::new(8);
    let sem = Arc::new(Semaphore::new(1, 1, "fifo").unwrap());
    let (first_tx, first_rx) = mpsc::channel();
    let first = {
        let (sem, workers) = (Arc::clone(&sem), workers.clone());
        thread::spawn(move || {
            workers.run(|| {
                first_tx
                    .send(sem.acquire(2, Timeout::After(SHORT * 4), &workers))
                    .unwrap();
            });
        })
    };
    while sem.waiting() == 0 {
        thread::sleep(Duration::from_millis(1));
    }
    let second = queue_waiter(&sem, &workers, 1);
    let third = queue_waiter(&sem, &workers, 2);
    assert_eq!(sem.count(), -4);
    // The first gives up (here: its timeout): the second gets the unit,
    // the third still waits.
    assert_eq!(first_rx.recv().unwrap(), Err(Status::TIMED_OUT));
    first.join().unwrap();
    assert_eq!(second.join().unwrap(), Ok(()));
    assert_eq!(sem.waiting(), 1);
    assert_eq!(sem.count(), -2);
    sem.release(2).unwrap();
    assert_eq!(third.join().unwrap(), Ok(()));
    assert_eq!(sem.count(), 0);
}

/// `B_RELEASE_ALL` wakes every waiter with what it asked for and leaves
/// nothing over; a negative count is the status they get; and
/// `B_RELEASE_IF_WAITING_ONLY` drops units nobody waits for
/// (`sem.cpp:release_sem_etc`).
#[test]
fn releasing_all_wakes_every_waiter() {
    let workers = Workers::new(8);
    let sem = Arc::new(Semaphore::new(1, 0, "all").unwrap());
    let waiters = [
        queue_waiter(&sem, &workers, 2),
        queue_waiter(&sem, &workers, 1),
    ];
    assert_eq!(sem.count(), -3);
    sem.release_etc(0, true, false).unwrap();
    for waiter in waiters {
        assert_eq!(waiter.join().unwrap(), Ok(()));
    }
    assert_eq!(sem.count(), 0);
    // Nobody waits: nothing to release.
    sem.release_etc(0, true, false).unwrap();
    sem.release_etc(3, false, true).unwrap();
    assert_eq!(sem.count(), 0);

    let waiter = queue_waiter(&sem, &workers, 1);
    sem.release_etc(haiku_abi::B_INTERRUPTED, true, false)
        .unwrap();
    assert_eq!(
        waiter.join().unwrap(),
        Err(Status::from_code(haiku_abi::B_INTERRUPTED))
    );
    assert_eq!(sem.count(), 0);
    assert_eq!(sem.release_etc(0, false, false), Err(Status::BAD_VALUE));
}

#[test]
fn deleting_a_semaphore_wakes_its_waiters() {
    let workers = Workers::new(4);
    let sem = Arc::new(Semaphore::new(1, 0, "d").unwrap());
    let waiter = {
        let (sem, workers) = (Arc::clone(&sem), workers.clone());
        thread::spawn(move || sem.acquire(1, Timeout::Never, &workers))
    };
    thread::sleep(SHORT);
    sem.delete();
    assert_eq!(waiter.join().unwrap(), Err(Status::BAD_SEM_ID));
    assert_eq!(sem.release(1), Err(Status::BAD_SEM_ID));
}

#[test]
fn ids_start_at_one_and_are_not_reused_at_once() {
    let mut table = IdTable::new();
    let a = table.add("a").unwrap();
    let b = table.add("b").unwrap();
    assert_eq!((a, b), (1, 2));
    assert_eq!(table.remove(a), Some("a"));
    let c = table.add("c").unwrap();
    assert_eq!(c, 3, "a deleted id is not handed out again at once");
    assert_eq!(table.get(a), None);
    assert_eq!(table.next_after(0), Some((2, &"b")));
    assert_eq!(table.next_after(2), Some((3, &"c")));
    assert_eq!(table.next_after(3), None);
    assert_eq!(table.len(), 2);
}

#[test]
fn teams_and_threads() {
    use hyclone_kernel::{GuestIds, Teams};
    let mut teams = Teams::new();
    let ids = GuestIds {
        uid: 0,
        gid: 0,
        euid: 0,
        egid: 0,
        suid: 0,
        sgid: 0,
    };
    assert!(
        !teams.add_thread(TeamId(10), ThreadId(11)),
        "no thread without its team"
    );
    assert!(teams.add_team(TeamId(10), ids));
    assert!(!teams.add_team(TeamId(10), ids));
    assert!(teams.add_thread(TeamId(10), ThreadId(10)));
    assert!(teams.add_thread(TeamId(10), ThreadId(11)));
    assert_eq!(teams.thread(ThreadId(11)).unwrap().team(), TeamId(10));
    assert_eq!(
        teams.thread(ThreadId(11)).unwrap().priority,
        haiku_abi::B_NORMAL_PRIORITY
    );
    assert_eq!(teams.remove_thread(ThreadId(11)), Some(1));
    assert_eq!(teams.remove_thread(ThreadId(11)), None);
    assert_eq!(teams.remove_thread(ThreadId(10)), Some(0));
    assert!(teams.remove_team(TeamId(10)).is_some());
    assert_eq!(teams.team_count(), 0);
}

/// A host handle that ends when told, and records the signals it sends.
#[derive(Debug, Default)]
struct TestHost {
    ended: std::sync::atomic::AtomicBool,
    signals: std::sync::Mutex<Vec<i32>>,
}

impl hyclone_kernel::HostThread for TestHost {
    fn ended(&self) -> bool {
        self.ended.load(std::sync::atomic::Ordering::Acquire)
    }

    fn signal(&self, signal: i32) -> Result<(), Status> {
        if self.ended() {
            return Err(Status::BAD_THREAD_ID);
        }
        self.signals.lock().unwrap().push(signal);
        Ok(())
    }
}

/// The thread table is the truth for a thread's life, as the kernel's
/// thread hash is (`thread.cpp:thread_exit` makes the thread invisible to
/// `Thread::Get` before it wakes its waiters): once its host handle says
/// it has ended, lookups and iteration no longer find it; only
/// `ended_thread` does, for its removal, and its id is not filed again
/// until it is removed.
#[test]
fn an_ended_thread_is_gone_from_the_lookups() {
    use hyclone_kernel::{GuestIds, Teams};
    let mut teams = Teams::new();
    assert!(teams.add_team(TeamId(10), GuestIds::default()));
    let host = Arc::new(TestHost::default());
    let other = Arc::new(TestHost::default());
    assert!(teams.add_host_thread(TeamId(10), ThreadId(10), Arc::clone(&host) as _));
    assert!(teams.add_host_thread(TeamId(10), ThreadId(11), Arc::clone(&other) as _));
    let filed = teams
        .thread(ThreadId(11))
        .and_then(|t| t.host().cloned())
        .unwrap();
    filed.signal(5).unwrap();
    assert_eq!(*other.signals.lock().unwrap(), [5]);

    other
        .ended
        .store(true, std::sync::atomic::Ordering::Release);
    let seen = (
        teams.thread(ThreadId(11)).is_none(),
        teams.thread_mut(ThreadId(11)).is_none(),
        teams.next_thread_of(TeamId(10), ThreadId(10)).is_none(),
        teams
            .next_thread_of(TeamId(10), ThreadId(0))
            .map(|t| t.id()),
        teams.ended_thread(ThreadId(11)).map(|t| t.team()),
        teams.ended_thread(ThreadId(10)).is_none(),
        filed.signal(5),
        teams.add_host_thread(TeamId(10), ThreadId(11), Arc::new(TestHost::default())),
    );
    assert_eq!(
        seen,
        (
            true,
            true,
            true,
            Some(ThreadId(10)),
            Some(TeamId(10)),
            true,
            Err(Status::BAD_THREAD_ID),
            false
        )
    );
    assert_eq!(teams.remove_thread(ThreadId(11)), Some(1));
    assert!(teams.add_host_thread(TeamId(10), ThreadId(11), Arc::new(TestHost::default())));
    assert!(teams.thread(ThreadId(11)).is_some());
    // A thread filed with no host handle never ends.
    assert!(teams.add_thread(TeamId(10), ThreadId(12)));
    assert!(
        teams
            .thread(ThreadId(12))
            .is_some_and(|t| !t.ended() && t.host().is_none())
    );
}

#[test]
fn a_waiter_does_not_hold_the_lock_while_it_waits_for_a_slot() {
    // One slot. A waits on the semaphore with its slot given back; B, with
    // the slot, releases it and then needs the semaphore's lock again. If A
    // waited for B's slot while holding that lock, neither could go on.
    let workers = Workers::new(1);
    let sem = Arc::new(Semaphore::new(1, 0, "deadlock").unwrap());
    let (done, finished) = mpsc::channel();

    let waiter = {
        let (sem, w, done) = (Arc::clone(&sem), workers.clone(), done.clone());
        workers
            .spawn(move || {
                done.send(("acquire", sem.acquire(1, Timeout::Never, &w)))
                    .unwrap();
            })
            .unwrap()
    };
    thread::sleep(SHORT);
    let releaser = {
        let (sem, w) = (Arc::clone(&sem), workers.clone());
        thread::spawn(move || {
            w.run(|| {
                sem.release(1).unwrap();
                // Long enough for the waiter to wake and want a slot back.
                thread::sleep(SHORT);
                let _ = sem.count();
            });
            done.send(("release", Ok(()))).unwrap();
        })
    };
    for _ in 0..2 {
        let (who, result) = finished
            .recv_timeout(Duration::from_secs(5))
            .expect("deadlock: a waiter held the lock while waiting for a slot");
        assert_eq!(result, Ok(()), "{who}");
    }
    waiter.join().unwrap();
    releaser.join().unwrap();
    assert_eq!(sem.count(), 0);
}

#[test]
fn a_refused_thread_is_not_filed_under_a_second_team() {
    use hyclone_kernel::{GuestIds, Teams};
    let mut teams = Teams::new();
    let ids = GuestIds::default();
    assert!(teams.add_team(TeamId(10), ids));
    assert!(teams.add_team(TeamId(20), ids));
    assert!(teams.add_thread(TeamId(10), ThreadId(11)));
    // The same thread again, under another team: refused, and team 20 must
    // not list it (removing team 20 would then remove team 10's thread).
    assert!(!teams.add_thread(TeamId(20), ThreadId(11)));
    assert!(teams.team(TeamId(20)).unwrap().threads().is_empty());
    assert!(teams.remove_team(TeamId(20)).is_some());
    assert_eq!(teams.thread(ThreadId(11)).unwrap().team(), TeamId(10));
}

#[test]
fn a_team_reusing_a_pid_is_a_new_incarnation() {
    use hyclone_kernel::{GuestIds, Teams};
    let mut teams = Teams::new();
    let ids = GuestIds::default();
    assert!(teams.add_team(TeamId(10), ids));
    let first = teams.team(TeamId(10)).unwrap().incarnation();
    // Adding again keeps the live team.
    assert!(!teams.add_team(TeamId(10), ids));
    assert_eq!(teams.team(TeamId(10)).unwrap().incarnation(), first);
    teams.remove_team(TeamId(10));
    assert!(teams.add_team(TeamId(10), ids));
    assert_ne!(teams.team(TeamId(10)).unwrap().incarnation(), first);
}
