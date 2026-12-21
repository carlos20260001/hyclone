//! Interruptible waits (ARCHITECTURE.md §25): a call's interruption ends
//! the kernel objects' waits the way the system's kernel ends a wait with
//! `B_CAN_INTERRUPT` or `B_KILL_CAN_INTERRUPT` (`thread.cpp:thread_block`),
//! on one worker slot, so an interrupted waiter must have given its slot
//! back.

use std::{
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

use hyclone_kernel::{
    Calls, Interruptible, Interruption, Mail, Message, Port, Semaphore, Status, ThreadEvents,
    Timeout, Wait, Workers,
};

const SHORT: Duration = Duration::from_millis(50);
const LONG: Duration = Duration::from_secs(5);

/// Runs `wait` as call 1 of a fresh connection on a thread of its own,
/// under a slot of `workers`; returns the connection's calls and the
/// result's channel.
fn waiter<R: Send + 'static>(
    workers: &Workers,
    level: Interruptible,
    wait: impl FnOnce(Wait<'_>) -> R + Send + 'static,
) -> (Arc<Calls>, mpsc::Receiver<R>) {
    let calls = Arc::new(Calls::after(0));
    let (done, result) = mpsc::channel();
    {
        let (calls, workers) = (Arc::clone(&calls), workers.clone());
        thread::spawn(move || {
            let running = calls.begin();
            let how = Wait::new(&workers).interruptible(&calls, level);
            let outcome = workers.run(|| wait(how));
            drop(running);
            let _ = done.send(outcome);
        });
    }
    (calls, result)
}

#[test]
fn a_signal_ends_a_semaphore_wait_and_gives_the_place_up() {
    let workers = Workers::new(1);
    let sem = Arc::new(Semaphore::new(1, 0, "s").unwrap());
    let (calls, result) = {
        let sem = Arc::clone(&sem);
        waiter(&workers, Interruptible::BySignal, move |how| {
            sem.acquire(1, Timeout::Never, how)
        })
    };
    thread::sleep(SHORT);
    assert_eq!(sem.count(), -1);
    // On one slot: the waiter gave it back, or this would not run.
    workers.run(|| assert!(calls.interrupt(1, Interruption::Signal)));
    assert_eq!(result.recv_timeout(LONG), Ok(Err(Status::INTERRUPTED)));
    // Its place is given up (`sem.cpp:remove_thread_from_sem`).
    assert_eq!(sem.count(), 0);
    assert_eq!(sem.waiting(), 0);
    assert_eq!(workers.free(), 1);
    assert!(calls.is_idle());
}

#[test]
fn an_interruption_that_came_first_ends_the_wait_at_once() {
    let workers = Workers::new(1);
    let port = Arc::new(Port::new(1, 1, "p").unwrap());
    let calls = Calls::after(0);
    // The interruption for call 1 comes before the server reads the call.
    assert!(calls.interrupt(1, Interruption::Signal));
    let running = calls.begin();
    let how = Wait::new(&workers).interruptible(&calls, Interruptible::BySignal);
    assert_eq!(
        workers.run(|| port.read(Timeout::Never, how)).err(),
        Some(Status::INTERRUPTED)
    );
    drop(running);
    // The next call is not touched by it.
    let running = calls.begin();
    let how = Wait::new(&workers).interruptible(&calls, Interruptible::BySignal);
    port.write(Message::default(), Timeout::Immediate, &workers)
        .unwrap();
    assert!(workers.run(|| port.read(Timeout::Never, how)).is_ok());
    drop(running);
}

#[test]
fn a_late_interruption_leaves_the_next_call_alone() {
    let workers = Workers::new(1);
    let sem = Arc::new(Semaphore::new(1, 0, "s").unwrap());
    let calls = Calls::after(0);
    drop(calls.begin());
    // Call 1 is over: its interruption is dropped.
    assert!(!calls.interrupt(1, Interruption::Kill));
    let running = calls.begin();
    sem.release(1).unwrap();
    let how = Wait::new(&workers).interruptible(&calls, Interruptible::BySignal);
    assert_eq!(workers.run(|| sem.acquire(1, Timeout::Never, how)), Ok(()));
    drop(running);
}

#[test]
fn units_handed_out_before_the_interruption_are_kept() {
    // Interrupted while woken: the hand-off wins (the waiter checks for
    // its units first, as the kernel favours the wake-up).
    let workers = Workers::new(2);
    let sem = Arc::new(Semaphore::new(1, 0, "s").unwrap());
    let (calls, result) = {
        let sem = Arc::clone(&sem);
        waiter(&workers, Interruptible::BySignal, move |how| {
            sem.acquire(1, Timeout::Never, how)
        })
    };
    thread::sleep(SHORT);
    sem.release(1).unwrap();
    calls.interrupt(1, Interruption::Signal);
    let outcome = result.recv_timeout(LONG).unwrap();
    // Either the units, or the interruption with the units left free.
    match outcome {
        Ok(()) => assert_eq!(sem.count(), 0),
        Err(status) => {
            assert_eq!(status, Status::INTERRUPTED);
            assert_eq!(sem.count(), 1);
        }
    }
}

#[test]
fn an_interrupted_block_leaves_the_wait_armed() {
    let workers = Workers::new(1);
    let events = Arc::new(ThreadEvents::new());
    let written = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (calls, result) = {
        let (events, written) = (Arc::clone(&events), Arc::clone(&written));
        waiter(&workers, Interruptible::BySignal, move |how| {
            events.block(
                Timeout::Never,
                how,
                || Ok(1),
                |status| {
                    written.lock().unwrap().push(status);
                    Ok(())
                },
            )
        })
    };
    thread::sleep(SHORT);
    workers.run(|| calls.interrupt(1, Interruption::Signal));
    assert_eq!(result.recv_timeout(LONG), Ok(Err(Status::INTERRUPTED)));
    // `thread.cpp:_user_block_thread`: an interruption leaves wait_status
    // as it is, still armed.
    assert!(written.lock().unwrap().is_empty());
}

#[test]
fn only_a_kill_ends_receive_data() {
    let workers = Workers::new(1);
    let events = Arc::new(ThreadEvents::new());
    let (calls, result) = {
        let events = Arc::clone(&events);
        waiter(&workers, Interruptible::ByKill, move |how| {
            events.receive(how).map(|mail| mail.code)
        })
    };
    thread::sleep(SHORT);
    // A caught signal does not end it (`_user_receive_data`:
    // `B_KILL_CAN_INTERRUPT`).
    workers.run(|| calls.interrupt(1, Interruption::Signal));
    assert!(result.recv_timeout(SHORT).is_err());
    workers.run(|| calls.interrupt(1, Interruption::Kill));
    assert_eq!(result.recv_timeout(LONG), Ok(Err(Status::INTERRUPTED)));
    // The mailbox is untouched: a message still goes in.
    let sender = Arc::clone(&events);
    workers
        .run(|| {
            sender.send(
                Mail {
                    sender: 1,
                    code: 5,
                    data: Vec::new(),
                },
                &workers,
            )
        })
        .unwrap();
    assert!(events.has_mail());
}

#[test]
fn a_kill_wakes_a_suspended_thread() {
    let workers = Workers::new(1);
    let events = Arc::new(ThreadEvents::new());
    events.suspend();
    let (calls, result) = {
        let events = Arc::clone(&events);
        waiter(&workers, Interruptible::ByKill, move |how| {
            events.wait_for_resume(how)
        })
    };
    thread::sleep(SHORT);
    workers.run(|| calls.interrupt(1, Interruption::Kill));
    assert_eq!(result.recv_timeout(LONG), Ok(Err(Status::INTERRUPTED)));
}

#[test]
fn a_wait_nothing_interrupts_ignores_interruptions() {
    let workers = Workers::new(1);
    let sem = Arc::new(Semaphore::new(1, 0, "s").unwrap());
    let (calls, result) = {
        let sem = Arc::clone(&sem);
        waiter(&workers, Interruptible::Never, move |how| {
            sem.acquire(1, Timeout::Never, how)
        })
    };
    thread::sleep(SHORT);
    workers.run(|| calls.interrupt(1, Interruption::Kill));
    assert!(result.recv_timeout(SHORT).is_err());
    sem.release(1).unwrap();
    assert_eq!(result.recv_timeout(LONG), Ok(Ok(())));
}
