//! Model checks of the kernel objects' locking with loom
//! (docs/rust/HARDENING.md, tooling item 7). Built only with `--cfg loom`
//! in the crate's test build (`tools/run-checks.sh loom`), where
//! `crate::sync` gives loom's mutexes, condition variables and threads, so
//! each model runs once per interleaving loom explores.
//!
//! What every model checks:
//!
//! - **No deadlock.** loom fails a run in which every thread is blocked.
//!   Most models use a pool of one worker slot, so a waiter must give its
//!   slot back while it waits, and must not hold the object's lock while it
//!   takes the slot again (antipattern pass 15), or the call that would wake
//!   it can never run.
//! - **No lost wake-up.** Each waiter is joined, so a wake-up that reached
//!   nobody, or the wrong waiter, leaves a thread blocked: a deadlock again.
//! - **Deletion wakes every waiter**, which then fails with the object's
//!   "bad id" status.
//! - **The pool's count**: every slot is free again at the end.
//!
//! What loom cannot check here: waits with a deadline. Its
//! `Condvar::wait_timeout` never times out (time does not advance in a
//! model) while `Instant` is the real clock, so only `Timeout::Never` and
//! `Timeout::Immediate` are modelled; the timed paths are covered by the
//! ordinary tests. loom also does not model spurious wake-ups (the wait
//! loops re-check their condition anyway), and a model is bounded: at most
//! [`PREEMPTIONS`] preemptions per run unless `LOOM_MAX_PREEMPTIONS` says
//! otherwise.

// The objects are shared through the standard library's `Arc`: an
// interruptible wait names its object to its call as an `Arc<dyn Wake>`,
// which loom's `Arc` cannot be turned into. Reference counts are not what
// these models check; the locks, waits and wake-ups are loom's.
use std::sync::Arc;

use loom::{
    model::Builder as Model,
    sync::atomic::{AtomicI32, AtomicUsize, Ordering},
    thread,
};

use crate::{
    Calls, Deliveries, Interruptible, Interruption, Mail, Message, Port, Selection, Semaphore,
    Status, TeamEvents, ThreadEvents, Timeout, Wait, Workers,
};

/// The preemption bound when `LOOM_MAX_PREEMPTIONS` is not set. Bugs of
/// this kind need few preemptions to show; three keeps every model under
/// a minute.
const PREEMPTIONS: usize = 3;

/// Runs `model` under loom, bounded by [`PREEMPTIONS`] unless the
/// environment sets a bound.
fn check(model: impl Fn() + Sync + Send + 'static) {
    let mut builder = Model::new();
    builder.preemption_bound.get_or_insert(PREEMPTIONS);
    builder.check(model);
}

fn message(code: i32) -> Message {
    Message {
        code,
        ..Message::default()
    }
}

fn mail(code: i32) -> Mail {
    Mail {
        sender: 1,
        code,
        data: Vec::new(),
    }
}

/// Spins (letting the other threads run) until `events` has a request out
/// that is not answered, and returns its ticket.
fn wait_for_request(events: &ThreadEvents) -> crate::RequestTicket {
    loop {
        if let Ok((ticket, _)) = events.acknowledge_request() {
            return ticket;
        }
        thread::yield_now();
    }
}

/// Pass 15's deadlock, as a model: with one slot, A waits on a semaphore;
/// B, holding the slot, releases it and then reads the count (so it needs
/// the semaphore's lock while A retakes its slot).
#[test]
fn a_semaphore_waiter_gives_its_slot_back_and_retakes_it_unlocked() {
    check(|| {
        let workers = Workers::new(1);
        let semaphore = Arc::new(Semaphore::new(1, 0, "s").unwrap());
        let waiter = {
            let (workers, semaphore) = (workers.clone(), Arc::clone(&semaphore));
            thread::spawn(move || workers.run(|| semaphore.acquire(1, Timeout::Never, &workers)))
        };
        let count = workers.run(|| {
            semaphore.release(1).unwrap();
            semaphore.count()
        });
        assert!(count <= 1);
        assert_eq!(waiter.join().unwrap(), Ok(()));
        assert_eq!(semaphore.count(), 0);
        assert_eq!(semaphore.waiting(), 0);
        assert_eq!(workers.free(), 1);
    });
}

/// Two waiters and two releases of one unit: both waiters get a unit,
/// whatever the order (`release` hands each unit to the head of the
/// queue, or keeps it free for a waiter not yet queued).
#[test]
fn every_released_unit_reaches_a_semaphore_waiter() {
    check(|| {
        let workers = Workers::new(1);
        let semaphore = Arc::new(Semaphore::new(1, 0, "s").unwrap());
        let waiters: Vec<_> = (0..2)
            .map(|_| {
                let (workers, semaphore) = (workers.clone(), Arc::clone(&semaphore));
                thread::spawn(move || {
                    workers.run(|| semaphore.acquire(1, Timeout::Never, &workers))
                })
            })
            .collect();
        for _ in 0..2 {
            workers.run(|| semaphore.release(1)).unwrap();
        }
        for waiter in waiters {
            assert_eq!(waiter.join().unwrap(), Ok(()));
        }
        assert_eq!(semaphore.count(), 0);
        assert_eq!(workers.free(), 1);
    });
}

/// Waiters for 2 and for 1 on a semaphore with one unit, in either order,
/// and releases of 2 then 1 on one slot: both are served whatever the
/// interleaving, and one unit is left (`sem.cpp:release_sem_etc` hands out
/// only each call's units, so when both wait the second release is what
/// serves the waiter for 1).
#[test]
fn semaphore_waiters_are_served_in_order() {
    check(|| {
        let workers = Workers::new(1);
        let semaphore = Arc::new(Semaphore::new(1, 1, "s").unwrap());
        let waiters: Vec<_> = [2, 1]
            .into_iter()
            .map(|count| {
                let (workers, semaphore) = (workers.clone(), Arc::clone(&semaphore));
                thread::spawn(move || {
                    workers.run(|| semaphore.acquire(count, Timeout::Never, &workers))
                })
            })
            .collect();
        workers.run(|| semaphore.release(2)).unwrap();
        workers.run(|| semaphore.release(1)).unwrap();
        for waiter in waiters {
            assert_eq!(waiter.join().unwrap(), Ok(()));
        }
        assert_eq!(semaphore.count(), 1);
        assert_eq!(semaphore.waiting(), 0);
        assert_eq!(workers.free(), 1);
    });
}

/// `B_RELEASE_ALL` wakes every waiter, wherever they are, and leaves the
/// count at 0.
#[test]
fn releasing_all_wakes_every_semaphore_waiter() {
    check(|| {
        let workers = Workers::new(1);
        let semaphore = Arc::new(Semaphore::new(1, 0, "s").unwrap());
        let waiter = {
            let (workers, semaphore) = (workers.clone(), Arc::clone(&semaphore));
            thread::spawn(move || workers.run(|| semaphore.acquire(2, Timeout::Never, &workers)))
        };
        // A release of all before the waiter queues would release nothing.
        while semaphore.waiting() == 0 {
            thread::yield_now();
        }
        workers
            .run(|| semaphore.release_etc(0, true, false))
            .unwrap();
        assert_eq!(waiter.join().unwrap(), Ok(()));
        assert_eq!(semaphore.count(), 0);
        assert_eq!(workers.free(), 1);
    });
}

/// Deleting a semaphore wakes both of its waiters, wherever they are.
#[test]
fn deleting_a_semaphore_wakes_every_waiter() {
    check(|| {
        let workers = Workers::new(1);
        let semaphore = Arc::new(Semaphore::new(1, 0, "s").unwrap());
        let waiters: Vec<_> = (0..2)
            .map(|_| {
                let (workers, semaphore) = (workers.clone(), Arc::clone(&semaphore));
                thread::spawn(move || {
                    workers.run(|| semaphore.acquire(1, Timeout::Never, &workers))
                })
            })
            .collect();
        workers.run(|| semaphore.delete());
        for waiter in waiters {
            assert_eq!(waiter.join().unwrap(), Err(Status::BAD_SEM_ID));
        }
        assert_eq!(workers.free(), 1);
    });
}

/// A port of one message, one slot: the second write waits for the reader,
/// and the reader waits for the writes; both hand the slot over.
#[test]
fn a_full_port_and_an_empty_one_hand_the_slot_over() {
    check(|| {
        let workers = Workers::new(1);
        let port = Arc::new(Port::new(1, 1, "p").unwrap());
        let reader = {
            let (workers, port) = (workers.clone(), Arc::clone(&port));
            thread::spawn(move || {
                let mut codes = Vec::new();
                for _ in 0..2 {
                    let read = workers.run(|| port.read(Timeout::Never, &workers));
                    codes.push(read.unwrap().code);
                }
                codes
            })
        };
        for code in 1..=2 {
            workers
                .run(|| port.write(message(code), Timeout::Never, &workers))
                .unwrap();
        }
        assert_eq!(reader.join().unwrap(), [1, 2]);
        assert_eq!(port.info().queue_count, 0);
        assert_eq!(workers.free(), 1);
    });
}

/// `message_info` looks without taking, so it passes the wake-up on: with
/// a reader and a looker both waiting, one message must still reach the
/// reader, whichever of them the write wakes.
#[test]
fn a_port_looker_passes_the_wake_up_to_a_reader() {
    check(|| {
        let workers = Workers::new(2);
        let port = Arc::new(Port::new(1, 1, "p").unwrap());
        let reader = {
            let (workers, port) = (workers.clone(), Arc::clone(&port));
            thread::spawn(move || workers.run(|| port.read(Timeout::Never, &workers)))
        };
        let looker = {
            let (workers, port) = (workers.clone(), Arc::clone(&port));
            thread::spawn(move || workers.run(|| port.message_info(Timeout::Never, &workers)))
        };
        workers
            .run(|| port.write(message(7), Timeout::Never, &workers))
            .unwrap();
        assert_eq!(reader.join().unwrap().map(|m| m.code), Ok(7));
        // The looker saw the message, or waits for another: deletion ends
        // its wait.
        port.delete();
        let looked = looker.join().unwrap();
        assert!(matches!(looked, Ok(_) | Err(Status::BAD_PORT_ID)));
        assert_eq!(workers.free(), 2);
    });
}

/// Deleting ports wakes a reader of an empty one and a writer to a full
/// one; closing wakes a writer too.
#[test]
fn deleting_or_closing_a_port_wakes_its_waiters() {
    check(|| {
        let workers = Workers::new(1);
        let empty = Arc::new(Port::new(1, 1, "empty").unwrap());
        let full = Arc::new(Port::new(1, 1, "full").unwrap());
        full.write(message(1), Timeout::Immediate, &workers)
            .unwrap();
        let reader = {
            let (workers, empty) = (workers.clone(), Arc::clone(&empty));
            thread::spawn(move || workers.run(|| empty.read(Timeout::Never, &workers)))
        };
        let writer = {
            let (workers, full) = (workers.clone(), Arc::clone(&full));
            thread::spawn(move || workers.run(|| full.write(message(2), Timeout::Never, &workers)))
        };
        workers.run(|| {
            empty.delete();
            full.close().unwrap();
        });
        assert_eq!(reader.join().unwrap(), Err(Status::BAD_PORT_ID));
        assert_eq!(writer.join().unwrap(), Err(Status::BAD_PORT_ID));
        // A closed port still hands out what it holds.
        assert_eq!(
            full.read(Timeout::Immediate, &workers).map(|m| m.code),
            Ok(1)
        );
        assert_eq!(workers.free(), 1);
    });
}

/// Closing an empty port wakes a reader and a looker waiting on it, and
/// both fail with `B_BAD_PORT_ID` (`port.cpp:close_port` notifies
/// `read_condition`); a closed, empty port then fails at once.
#[test]
fn closing_an_empty_port_wakes_its_readers() {
    check(|| {
        let workers = Workers::new(1);
        let port = Arc::new(Port::new(1, 1, "p").unwrap());
        let reader = {
            let (workers, port) = (workers.clone(), Arc::clone(&port));
            thread::spawn(move || workers.run(|| port.read(Timeout::Never, &workers)))
        };
        let looker = {
            let (workers, port) = (workers.clone(), Arc::clone(&port));
            thread::spawn(move || workers.run(|| port.message_info(Timeout::Never, &workers)))
        };
        workers.run(|| port.close()).unwrap();
        assert_eq!(reader.join().unwrap(), Err(Status::BAD_PORT_ID));
        assert_eq!(looker.join().unwrap(), Err(Status::BAD_PORT_ID));
        assert_eq!(
            workers.run(|| port.read(Timeout::Never, &workers)),
            Err(Status::BAD_PORT_ID)
        );
        assert_eq!(workers.free(), 1);
    });
}

/// The pool's limit holds: two spawned calls on one slot never run at the
/// same time, and both run.
#[test]
fn the_pool_runs_one_call_per_slot() {
    check(|| {
        let workers = Workers::new(1);
        let running = Arc::new(AtomicUsize::new(0));
        let ran = Arc::new(AtomicUsize::new(0));
        let calls: Vec<_> = (0..2)
            .map(|_| {
                let (running, ran) = (Arc::clone(&running), Arc::clone(&ran));
                workers
                    .spawn(move || {
                        assert_eq!(running.fetch_add(1, Ordering::SeqCst), 0);
                        ran.fetch_add(1, Ordering::SeqCst);
                        running.fetch_sub(1, Ordering::SeqCst);
                    })
                    .unwrap()
            })
            .collect();
        for call in calls {
            call.join().unwrap();
        }
        assert_eq!(ran.load(Ordering::SeqCst), 2);
        assert_eq!(workers.free(), 1);
    });
}

/// `send_data` waits for the mailbox to empty, `receive_data` for a
/// message; on one slot each must hand it to the other.
#[test]
fn mail_is_handed_over_on_one_slot() {
    check(|| {
        let workers = Workers::new(1);
        let events = Arc::new(ThreadEvents::new());
        let sender = {
            let (workers, events) = (workers.clone(), Arc::clone(&events));
            thread::spawn(move || {
                for code in 1..=2 {
                    workers.run(|| events.send(mail(code), &workers)).unwrap();
                }
            })
        };
        for code in 1..=2 {
            let received = workers.run(|| events.receive(&workers)).unwrap();
            assert_eq!(received.code, code);
        }
        sender.join().unwrap();
        assert!(!events.has_mail());
        assert_eq!(workers.free(), 1);
    });
}

/// Removing a thread wakes its receiver and the thread waiting to be
/// resumed.
#[test]
fn removing_a_thread_wakes_every_waiter() {
    check(|| {
        let workers = Workers::new(1);
        let events = Arc::new(ThreadEvents::new());
        events.suspend();
        let receiver = {
            let (workers, events) = (workers.clone(), Arc::clone(&events));
            thread::spawn(move || workers.run(|| events.receive(&workers)))
        };
        let resumer = {
            let (workers, events) = (workers.clone(), Arc::clone(&events));
            thread::spawn(move || workers.run(|| events.wait_for_resume(&workers)))
        };
        workers.run(|| events.remove());
        assert_eq!(receiver.join().unwrap(), Err(Status::BAD_THREAD_ID));
        resumer.join().unwrap().unwrap();
        assert_eq!(workers.free(), 1);
    });
}

/// `block_thread` against `unblock_thread`, with the guest's `wait_status`
/// word as an atomic: whether the unblock comes before the block's check or
/// during its wait, the blocked thread ends with the unblock's status.
#[test]
fn an_unblock_is_never_lost() {
    check(|| {
        let workers = Workers::new(1);
        let events = Arc::new(ThreadEvents::new());
        let word = Arc::new(AtomicI32::new(1));
        let blocked = {
            let (workers, events, word) = (workers.clone(), Arc::clone(&events), Arc::clone(&word));
            thread::spawn(move || {
                workers.run(|| {
                    events.block(
                        Timeout::Never,
                        &workers,
                        || Ok(word.load(Ordering::SeqCst)),
                        |status| {
                            word.store(status, Ordering::SeqCst);
                            Ok(())
                        },
                    )
                })
            })
        };
        workers
            .run(|| {
                events.unblock(-7, |status| {
                    word.store(status, Ordering::SeqCst);
                    Ok(())
                })
            })
            .unwrap();
        assert_eq!(blocked.join().unwrap(), Ok(-7));
        assert_eq!(word.load(Ordering::SeqCst), -7);
        assert_eq!(workers.free(), 1);
    });
}

/// A request is answered while its requester waits, on one slot.
#[test]
fn a_request_gets_its_answer() {
    check(|| {
        let workers = Workers::new(1);
        let events = Arc::new(ThreadEvents::new());
        let requester = {
            let (workers, events) = (workers.clone(), Arc::clone(&events));
            thread::spawn(move || {
                workers.run(|| events.request(vec![1], Timeout::Never, &workers, || Ok(())))
            })
        };
        let ticket = wait_for_request(&events);
        workers
            .run(|| events.answer_request(ticket, Ok(42)))
            .unwrap();
        assert_eq!(requester.join().unwrap(), Ok(42));
        assert!(!events.has_request());
        assert_eq!(workers.free(), 1);
    });
}

/// Antipattern pass 31: a request answered just before its thread is
/// removed keeps its answer. The interleaving this model found: the thread
/// answers (`answer_request` stores the reply and wakes the requester), the
/// thread is removed before the requester runs again (`remove` dropped the
/// request with its answer and set `gone`), and the requester then found
/// no request and returned `B_BAD_THREAD_ID`: a reply the guest gave was
/// lost. The C++ server's requester holds a future the reply has already
/// set, so it gets the reply.
#[test]
fn an_answer_survives_the_threads_removal() {
    check(|| {
        let workers = Workers::new(1);
        let events = Arc::new(ThreadEvents::new());
        let requester = {
            let (workers, events) = (workers.clone(), Arc::clone(&events));
            thread::spawn(move || {
                workers.run(|| events.request(vec![1], Timeout::Never, &workers, || Ok(())))
            })
        };
        let ticket = wait_for_request(&events);
        workers.run(|| {
            events.answer_request(ticket, Ok(42)).unwrap();
            events.remove();
        });
        assert_eq!(requester.join().unwrap(), Ok(42));
        assert!(!events.has_request());
        assert_eq!(workers.free(), 1);
    });
}

/// Two requesters take turns (the second waits for the first to end), and
/// removing the thread ends whichever is still out.
#[test]
fn requests_take_turns_and_removal_ends_them() {
    check(|| {
        let workers = Workers::new(1);
        let events = Arc::new(ThreadEvents::new());
        let requesters: Vec<_> = (1..=2)
            .map(|byte| {
                let (workers, events) = (workers.clone(), Arc::clone(&events));
                thread::spawn(move || {
                    workers.run(|| events.request(vec![byte], Timeout::Never, &workers, || Ok(())))
                })
            })
            .collect();
        let ticket = wait_for_request(&events);
        let args = events.request_args(ticket).unwrap();
        workers
            .run(|| events.answer_request(ticket, Ok(i64::from(args[0]))))
            .unwrap();
        workers.run(|| events.remove());
        let mut results: Vec<_> = requesters.into_iter().map(|r| r.join().unwrap()).collect();
        results.sort_by_key(Result::is_err);
        // The answered request gets its answer even when the thread goes
        // before its requester wakes; the other was out, or waiting its
        // turn, when the thread went.
        assert!(matches!(results[0], Ok(1 | 2)));
        assert_eq!(results[1], Err(Status::BAD_THREAD_ID));
        assert_eq!(workers.free(), 1);
    });
}

/// A forked child waits for the unlock; a team waiting for an exec to end
/// is woken by the mark clearing; removal ends both waits.
#[test]
fn team_waits_end_on_unlock_exec_or_removal() {
    check(|| {
        let workers = Workers::new(1);
        let team = Arc::new(TeamEvents::new());
        team.set_exec(true);
        let child = {
            let (workers, team) = (workers.clone(), Arc::clone(&team));
            thread::spawn(move || workers.run(|| team.wait_for_fork_unlock(&workers)))
        };
        let exec = {
            let (workers, team) = (workers.clone(), Arc::clone(&team));
            thread::spawn(move || workers.run(|| team.wait_for_exec(Timeout::Never, &workers)))
        };
        workers.run(|| {
            team.unlock_fork();
            team.set_exec(false);
        });
        assert_eq!(child.join().unwrap(), Ok(()));
        assert!(exec.join().unwrap());

        let gone = Arc::new(TeamEvents::new());
        let orphan = {
            let (workers, gone) = (workers.clone(), Arc::clone(&gone));
            thread::spawn(move || workers.run(|| gone.wait_for_fork_unlock(&workers)))
        };
        workers.run(|| gone.remove());
        assert_eq!(orphan.join().unwrap(), Err(Status::BAD_TEAM_ID));
        assert_eq!(workers.free(), 1);
    });
}

/// R2f's notification queue: a message pushed while the delivery thread
/// waits wakes it, and the close that follows ends its loop; nothing is
/// delivered twice and no wake-up is lost.
#[test]
fn a_delivery_wakes_the_thread_and_the_close_ends_it() {
    check(|| {
        let queue = Arc::new(Deliveries::new());
        let thread = {
            let queue = Arc::clone(&queue);
            thread::spawn(move || {
                let mut got = Vec::new();
                while let Some(delivery) = queue.pop() {
                    got.push(delivery.message);
                }
                got
            })
        };
        let pushed = queue.push(vec![1], &[(1, 0)]);
        // Close only once the message was taken: the close drops what is
        // still queued, so the result would depend on the interleaving.
        while !queue.is_empty() {
            thread::yield_now();
        }
        queue.close();
        assert_eq!(pushed, 1);
        assert_eq!(thread.join().unwrap(), [vec![1]]);
    });
}

/// Closing the queue while the delivery thread waits on an empty queue
/// ends its wait (the teardown of a messaging service whose registrar
/// went), and a push racing with the close is either delivered or
/// dropped, never left behind with the thread gone.
#[test]
fn closing_ends_the_delivery_threads_wait() {
    check(|| {
        let queue = Arc::new(Deliveries::new());
        let thread = {
            let queue = Arc::clone(&queue);
            thread::spawn(move || {
                let mut count = 0usize;
                while queue.pop().is_some() {
                    count += 1;
                }
                count
            })
        };
        let pusher = {
            let queue = Arc::clone(&queue);
            thread::spawn(move || queue.push(vec![2], &[(2, 0)]))
        };
        queue.close();
        let pushed = pusher.join().unwrap();
        let delivered = thread.join().unwrap();
        assert!(delivered <= pushed);
        assert!(queue.is_empty());
    });
}

/// Runs `wait` on a new thread as call 1 of `calls`, under a slot of
/// `workers`.
fn interruptible<R: Send + 'static>(
    workers: &Workers,
    calls: &Arc<Calls>,
    level: Interruptible,
    wait: impl FnOnce(Wait<'_>) -> R + Send + 'static,
) -> thread::JoinHandle<R> {
    let (workers, calls) = (workers.clone(), Arc::clone(calls));
    thread::spawn(move || {
        let running = calls.begin();
        let how = Wait::new(&workers).interruptible(&calls, level);
        let result = workers.run(|| wait(how));
        drop(running);
        result
    })
}

/// ARCHITECTURE.md §25: an interruption, whether it comes before the call
/// begins, before it waits or while it waits, ends a semaphore wait on one
/// slot; the waiter gives its place and its slot back.
#[test]
fn an_interruption_ends_a_semaphore_wait() {
    check(|| {
        let workers = Workers::new(1);
        let calls = Arc::new(Calls::after(0));
        let semaphore = Arc::new(Semaphore::new(1, 0, "s").unwrap());
        let waiter = {
            let semaphore = Arc::clone(&semaphore);
            interruptible(&workers, &calls, Interruptible::BySignal, move |how| {
                semaphore.acquire(1, Timeout::Never, how)
            })
        };
        assert!(workers.run(|| calls.interrupt(1, Interruption::Signal)));
        assert_eq!(waiter.join().unwrap(), Err(Status::INTERRUPTED));
        assert_eq!(semaphore.count(), 0);
        assert_eq!(semaphore.waiting(), 0);
        assert_eq!(workers.free(), 1);
        assert!(calls.is_idle());
    });
}

/// A release and an interruption at once: the waiter has the unit, or is
/// interrupted and the unit stays free; it never hangs and never loses it.
#[test]
fn an_interruption_racing_a_release_loses_no_unit() {
    check(|| {
        let workers = Workers::new(1);
        let calls = Arc::new(Calls::after(0));
        let semaphore = Arc::new(Semaphore::new(1, 0, "s").unwrap());
        let waiter = {
            let semaphore = Arc::clone(&semaphore);
            interruptible(&workers, &calls, Interruptible::BySignal, move |how| {
                semaphore.acquire(1, Timeout::Never, how)
            })
        };
        let interrupter = {
            let (workers, calls) = (workers.clone(), Arc::clone(&calls));
            thread::spawn(move || workers.run(|| calls.interrupt(1, Interruption::Kill)))
        };
        workers.run(|| semaphore.release(1)).unwrap();
        interrupter.join().unwrap();
        match waiter.join().unwrap() {
            Ok(()) => assert_eq!(semaphore.count(), 0),
            Err(status) => {
                assert_eq!(status, Status::INTERRUPTED);
                assert_eq!(semaphore.count(), 1);
            }
        }
        assert_eq!(semaphore.waiting(), 0);
        assert_eq!(workers.free(), 1);
    });
}

/// The ticket: an interruption of call 1 never ends call 2's wait,
/// whenever it comes (before call 1, during it, or after it).
#[test]
fn an_interruption_never_reaches_a_later_call() {
    check(|| {
        let workers = Workers::new(1);
        let calls = Arc::new(Calls::after(0));
        let semaphore = Arc::new(Semaphore::new(1, 0, "s").unwrap());
        let waiter = {
            let (workers, calls, semaphore) =
                (workers.clone(), Arc::clone(&calls), Arc::clone(&semaphore));
            thread::spawn(move || {
                // Call 1 does not wait; call 2 does.
                drop(calls.begin());
                let running = calls.begin();
                let how = Wait::new(&workers).interruptible(&calls, Interruptible::BySignal);
                let result = workers.run(|| semaphore.acquire(1, Timeout::Never, how));
                drop(running);
                result
            })
        };
        workers.run(|| calls.interrupt(1, Interruption::Kill));
        workers.run(|| semaphore.release(1)).unwrap();
        assert_eq!(waiter.join().unwrap(), Ok(()));
        assert_eq!(workers.free(), 1);
    });
}

/// A port reader and an interruption: the message is read, or the read is
/// interrupted and the message stays queued for the next reader.
#[test]
fn an_interrupted_port_reader_leaves_the_message() {
    check(|| {
        let workers = Workers::new(1);
        let calls = Arc::new(Calls::after(0));
        let port = Arc::new(Port::new(1, 1, "p").unwrap());
        let reader = {
            let port = Arc::clone(&port);
            interruptible(&workers, &calls, Interruptible::BySignal, move |how| {
                port.read(Timeout::Never, how).map(|m| m.code)
            })
        };
        let interrupter = {
            let (workers, calls) = (workers.clone(), Arc::clone(&calls));
            thread::spawn(move || workers.run(|| calls.interrupt(1, Interruption::Signal)))
        };
        workers
            .run(|| port.write(message(4), Timeout::Never, &workers))
            .unwrap();
        interrupter.join().unwrap();
        match reader.join().unwrap() {
            Ok(code) => {
                assert_eq!(code, 4);
                assert_eq!(port.info().queue_count, 0);
            }
            Err(status) => {
                assert_eq!(status, Status::INTERRUPTED);
                assert_eq!(port.info().queue_count, 1);
            }
        }
        assert_eq!(workers.free(), 1);
    });
}

/// `block_thread`, `unblock_thread` and an interruption at once: the
/// blocked thread ends with the unblock's status or `B_INTERRUPTED`, and
/// an interruption never writes the guest's word (it stays armed unless
/// the unblock wrote it).
#[test]
fn block_unblock_and_interrupt_agree() {
    check(|| {
        let workers = Workers::new(1);
        let calls = Arc::new(Calls::after(0));
        let events = Arc::new(ThreadEvents::new());
        let word = Arc::new(AtomicI32::new(1));
        let blocked = {
            let (events, word) = (Arc::clone(&events), Arc::clone(&word));
            interruptible(&workers, &calls, Interruptible::BySignal, move |how| {
                events.block(
                    Timeout::Never,
                    how,
                    || Ok(word.load(Ordering::SeqCst)),
                    |status| {
                        word.store(status, Ordering::SeqCst);
                        Ok(())
                    },
                )
            })
        };
        let interrupter = {
            let (workers, calls) = (workers.clone(), Arc::clone(&calls));
            thread::spawn(move || workers.run(|| calls.interrupt(1, Interruption::Signal)))
        };
        workers
            .run(|| {
                events.unblock(-7, |status| {
                    word.store(status, Ordering::SeqCst);
                    Ok(())
                })
            })
            .unwrap();
        interrupter.join().unwrap();
        match blocked.join().unwrap() {
            Ok(status) => assert_eq!(status, -7),
            Err(status) => assert_eq!(status, Status::INTERRUPTED),
        }
        // Only the unblock writes the word.
        assert_eq!(word.load(Ordering::SeqCst), -7);
        assert_eq!(workers.free(), 1);
    });
}

/// `wait_for_objects` (ARCHITECTURE.md §25): a wait on a selection that
/// watches a semaphore ends when the semaphore is released, or when the
/// call is interrupted, whichever comes first; on one slot, and the
/// selection leaves the semaphore when deselected.
#[test]
fn a_selection_wait_ends_on_a_release_or_an_interruption() {
    check(|| {
        let workers = Workers::new(1);
        let calls = Arc::new(Calls::after(0));
        let semaphore = Arc::new(Semaphore::new(1, 0, "s").unwrap());
        let selection = Arc::new(Selection::new(&[crate::EVENT_ACQUIRE_SEMAPHORE]));
        semaphore.select(&selection, 0).unwrap();
        let waiter = {
            let selection = Arc::clone(&selection);
            interruptible(&workers, &calls, Interruptible::BySignal, move |how| {
                selection.wait(Timeout::Never, how)
            })
        };
        let interrupter = {
            let (workers, calls) = (workers.clone(), Arc::clone(&calls));
            thread::spawn(move || workers.run(|| calls.interrupt(1, Interruption::Signal)))
        };
        workers.run(|| semaphore.release(1)).unwrap();
        interrupter.join().unwrap();
        match waiter.join().unwrap() {
            Ok(()) => assert_eq!(selection.events(), [crate::EVENT_ACQUIRE_SEMAPHORE]),
            Err(status) => assert_eq!(status, Status::INTERRUPTED),
        }
        semaphore.deselect(&selection);
        assert_eq!(semaphore.count(), 1);
        assert_eq!(workers.free(), 1);
    });
}
