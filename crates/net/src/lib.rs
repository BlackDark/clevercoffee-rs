//! What several network tasks wait for at the same time: the state of a network and
//! a turn at a shared resource.
//!
//! Most wait functions of the embassy crates keep one waker. When a second task waits,
//! it wakes the first, which registers again and wakes the second: the executor never
//! sleeps (ADR 0008). The types here keep one waker per waiting task. One task watches
//! an interface and [publishes](Network::publish) its state; every other task waits here.

#![no_std]

use core::net::Ipv4Addr;

use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::mutex::{Mutex, MutexGuard};
use embassy_sync::semaphore::{FairSemaphore, Semaphore, SemaphoreReleaser};
use embassy_sync::watch::{Receiver, Watch};

/// The state of one network interface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub link_up: bool,
    /// The device's address, `None` until configured.
    pub ip: Option<Ipv4Addr>,
}

/// One network interface as seen by up to `N` tasks.
#[allow(missing_debug_implementations)] // `Watch` has none.
pub struct Network<const N: usize>(Watch<NoopRawMutex, State, N>);

impl<const N: usize> Default for Network<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Network<N> {
    /// A network whose link is down.
    pub const fn new() -> Self {
        Self(Watch::new_with(State {
            link_up: false,
            ip: None,
        }))
    }

    /// Wakes the waiting tasks if `state` is news.
    pub fn publish(&self, state: State) {
        self.0.sender().send_if_modified(|current| {
            let changed = *current != Some(state);
            *current = Some(state);
            changed
        });
    }

    /// One task's view. `None` when `N` tasks have one already.
    pub fn waiter(&self) -> Option<Waiter<'_, N>> {
        self.0.receiver().map(Waiter)
    }
}

/// One task's view of a [`Network`].
#[allow(missing_debug_implementations)]
pub struct Waiter<'a, const N: usize>(Receiver<'a, NoopRawMutex, State, N>);

impl<const N: usize> Waiter<'_, N> {
    pub fn is_link_up(&mut self) -> bool {
        self.0.try_get().is_some_and(|s| s.link_up)
    }

    pub async fn link_up(&mut self) {
        self.0.get_and(|s| s.link_up).await;
    }

    pub async fn link_down(&mut self) {
        self.0.get_and(|s| !s.link_up).await;
    }

    /// The device's address, once it has one.
    pub async fn ip(&mut self) -> Ipv4Addr {
        loop {
            if let Some(ip) = self.0.get_and(|s| s.ip.is_some()).await.ip {
                return ip;
            }
        }
    }

    /// Until the device's address is no longer `ip`.
    pub async fn ip_lost(&mut self, ip: Ipv4Addr) {
        self.0.get_and(|s| s.ip != Some(ip)).await;
    }
}

/// A resource up to `N + 1` tasks use in turn, first come first served.
#[allow(missing_debug_implementations)]
pub struct Turns<T, const N: usize> {
    /// Queues the waiting tasks. Only its holder locks `inner`, which so never waits:
    /// embassy's `Mutex` keeps a single waker.
    queue: FairSemaphore<NoopRawMutex, N>,
    inner: Mutex<NoopRawMutex, T>,
}

/// Access to the resource of a [`Turns`]; dropping it passes the turn on.
#[allow(missing_debug_implementations)]
pub struct Turn<'a, T, const N: usize> {
    // Fields drop in order: the lock is free before the next task gets its turn.
    pub resource: MutexGuard<'a, NoopRawMutex, T>,
    _permit: SemaphoreReleaser<'a, FairSemaphore<NoopRawMutex, N>>,
}

impl<T, const N: usize> Turns<T, N> {
    pub const fn new(resource: T) -> Self {
        Self {
            queue: FairSemaphore::new(1),
            inner: Mutex::new(resource),
        }
    }

    /// Waits for this task's turn. `None` when `N` tasks wait already.
    pub async fn turn(&self) -> Option<Turn<'_, T, N>> {
        let permit = self.queue.acquire(1).await.ok()?;
        Some(Turn {
            resource: self.inner.lock().await,
            _permit: permit,
        })
    }
}

#[cfg(test)]
mod tests;
