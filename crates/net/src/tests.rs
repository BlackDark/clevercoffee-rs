extern crate std;

use core::cell::Cell;
use core::future::Future;
use core::net::Ipv4Addr;
use core::pin::Pin;
use core::task::{Context, Poll, Waker};
use std::boxed::Box;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Wake;
use std::vec::Vec;

use super::*;

struct Woken(AtomicBool);

impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::Relaxed);
    }
}

struct Task<'a> {
    future: Pin<Box<dyn Future<Output = ()> + 'a>>,
    woken: Arc<Woken>,
}

/// Runs tasks as an executor does: polls whoever was woken.
#[derive(Default)]
struct Executor<'a>(Vec<Task<'a>>);

impl<'a> Executor<'a> {
    fn spawn(&mut self, future: impl Future<Output = ()> + 'a) {
        self.0.push(Task {
            future: Box::pin(future),
            woken: Arc::new(Woken(AtomicBool::new(true))),
        });
    }

    /// Polls until every task sleeps; the number of polls it took.
    fn run_until_idle(&mut self) -> usize {
        let mut polls = 0;
        loop {
            let before = polls;
            self.0.retain_mut(|task| {
                if !task.woken.0.swap(false, Ordering::Relaxed) {
                    return true;
                }
                polls += 1;
                let waker = Waker::from(task.woken.clone());
                task.future.as_mut().poll(&mut Context::from_waker(&waker)) == Poll::Pending
            });
            if polls == before {
                return polls;
            }
            assert!(polls < 1000, "tasks keep waking each other");
        }
    }
}

const IP: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 2);
const UP: State = State {
    link_up: true,
    ip: Some(IP),
};

#[test]
fn waiting_tasks_sleep_and_all_wake() {
    let net = Network::<4>::new();
    net.publish(UP);
    let done = Cell::new(0);
    let mut ex = Executor::default();
    for _ in 0..4 {
        let mut waiter = net.waiter().unwrap();
        let done = &done;
        ex.spawn(async move {
            waiter.link_down().await;
            done.set(done.get() + 1);
        });
    }
    assert_eq!(ex.run_until_idle(), 4);
    net.publish(UP);
    assert_eq!(ex.run_until_idle(), 0, "nothing new");
    net.publish(State::default());
    assert_eq!(ex.run_until_idle(), 4);
    assert_eq!(done.get(), 4);
}

#[test]
fn a_new_address_ends_the_old_one() {
    let net = Network::<1>::new();
    let seen = Cell::new(None);
    let mut waiter = net.waiter().unwrap();
    let mut ex = Executor::default();
    ex.spawn(async {
        let ip = waiter.ip().await;
        waiter.ip_lost(ip).await;
        seen.set(Some(waiter.ip().await));
    });
    net.publish(UP);
    ex.run_until_idle();
    assert_eq!(seen.get(), None);
    let new = Ipv4Addr::new(10, 0, 0, 3);
    net.publish(State { ip: Some(new), ..UP });
    ex.run_until_idle();
    assert_eq!(seen.get(), Some(new));
}

#[test]
fn a_waiter_slot_returns() {
    let net = Network::<1>::new();
    let first = net.waiter();
    assert!(first.is_some());
    assert!(net.waiter().is_none());
    drop(first);
    assert!(net.waiter().is_some());
}

/// The HTTP workers: each waits for its turn at the listener or the link going down.
#[test]
fn turns_are_in_order_and_queued_tasks_sleep() {
    let net = Network::<4>::new();
    net.publish(UP);
    let turns = Turns::<Vec<usize>, 4>::new(Vec::new());
    let request = Network::<4>::new();
    let mut ex = Executor::default();
    for id in 0..4 {
        let mut request = request.waiter().unwrap();
        let turns = &turns;
        ex.spawn(async move {
            let mut turn = turns.turn().await.unwrap();
            request.link_up().await;
            turn.resource.push(id);
        });
    }
    assert_eq!(ex.run_until_idle(), 4);
    request.publish(UP);
    ex.run_until_idle();
    assert_eq!(*turns.inner.try_lock().unwrap(), [0, 1, 2, 3]);
}

/// A worker that gives up its place in the queue does not block the others.
#[test]
fn a_cancelled_wait_passes_the_turn_on() {
    let turns = Turns::<(), 4>::new(());
    let got = Cell::new(false);
    let first = Network::<1>::new();
    let mut hold = first.waiter().unwrap();
    let mut ex = Executor::default();
    let turns = &turns;
    ex.spawn(async move {
        let _turn = turns.turn().await;
        hold.link_up().await;
    });
    ex.spawn(async move {
        let _ = turns.turn().await;
    });
    ex.spawn(async {
        got.set(turns.turn().await.is_some());
    });
    ex.run_until_idle();
    drop(ex.0.remove(1));
    first.publish(UP);
    ex.run_until_idle();
    assert!(got.get());
}
