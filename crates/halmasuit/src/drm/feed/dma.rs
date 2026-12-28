//! A slot is either here (leased or released) or exclusively owned by
//! Feed while drawing / waiting for its fence. Never move a slot between
//! subscriptions: the receiver can keep a writable fd indefinitely.

use std::io;
use std::rc::{Rc, Weak};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};

use halmasuit::wallpaper_wire as wire;
use nix::poll::{PollFd, PollFlags, poll};
use smithay::backend::allocator::dmabuf::{AsDmabuf, Dmabuf};
use smithay::backend::allocator::gbm::GbmAllocator;
use smithay::backend::allocator::{Allocator, Buffer, Format, Modifier};
use smithay::backend::drm::DrmDeviceFd;
use smithay::backend::renderer::Bind;
use smithay::backend::renderer::gles::{Capability, GlesRenderer};
use smithay::reexports::rustix::fs::fstat;

use crate::wallpaper_feed::Subscription;

pub(super) struct Pool<T>(Vec<Slot<T>>);

impl<T> Default for Pool<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

struct Slot<T> {
    owner: Weak<Subscription>,
    lease: Option<u64>,
    buffer: T,
}

impl<T> Pool<T> {
    pub(super) fn retain(&mut self, foreground: u32) {
        self.0.retain(|slot| {
            slot.owner
                .upgrade()
                .is_some_and(|peer| peer.pid == foreground)
        });
    }

    pub(super) fn publish(&mut self, peer: &Rc<Subscription>, lease: u64, buffer: T) {
        debug_assert!(self.0.len() < wire::SLOTS);
        self.0.push(Slot {
            owner: Rc::downgrade(peer),
            lease: Some(lease),
            buffer,
        });
    }

    pub(super) fn release(&mut self, peer: &Rc<Subscription>, lease: u64) {
        // Ignore stale releases from a parked login after retirement.
        if let Some(slot) = self
            .0
            .iter_mut()
            .find(|slot| slot.lease == Some(lease) && slot.owner.ptr_eq(&Rc::downgrade(peer)))
        {
            slot.lease = None;
        }
    }

    fn take(
        &mut self,
        peer: &Rc<Subscription>,
        ready: impl Fn(&T) -> bool,
        allocate: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        if let Some(i) = self.0.iter().position(|slot| {
            slot.lease.is_none() && slot.owner.ptr_eq(&Rc::downgrade(peer)) && ready(&slot.buffer)
        }) {
            return Ok(self.0.swap_remove(i).buffer);
        }
        if self.0.len() >= wire::SLOTS {
            return Err(io::ErrorKind::Unsupported.into());
        }
        allocate()
    }
}

// Only unpublished allocations can cross the login preparation boundary.
// None of these buffers has ever been drawn into or sent to another peer.
pub(super) struct Preparation<T> {
    incoming: Receiver<T>,
    bound: Vec<T>,
}

impl<T> Preparation<T> {
    pub(super) fn new() -> (Self, SyncSender<T>) {
        let (tx, incoming) = sync_channel(wire::SLOTS);
        (
            Self {
                incoming,
                bound: Vec::new(),
            },
            tx,
        )
    }

    fn take(&mut self, matches: impl Fn(&T) -> bool) -> io::Result<Option<T>> {
        // A fast resume can beat the worker. Retry this pull on its normal
        // deadline instead of allocating the same target on the render thread.
        loop {
            let target = match self
                .bound
                .pop()
                .map_or_else(|| self.incoming.try_recv(), Ok)
            {
                Ok(target) => target,
                Err(TryRecvError::Empty) => return Err(io::ErrorKind::WouldBlock.into()),
                Err(TryRecvError::Disconnected) => return Ok(None),
            };
            if matches(&target) {
                return Ok(Some(target));
            }
        }
    }
}

impl Preparation<Dmabuf> {
    // EGL stays on the render thread. Import at most one target per turn.
    pub(super) fn prime(&mut self, renderer: &mut GlesRenderer) -> bool {
        let Ok(mut buffer) = self.incoming.try_recv() else {
            return false;
        };
        if renderer.bind(&mut buffer).is_ok() {
            self.bound.push(buffer);
        }
        true
    }
}

fn eligible<'a>(formats: impl Iterator<Item = &'a Format>) -> Vec<Modifier> {
    formats
        .filter(|f| f.code == wire::FORMAT && f.modifier != Modifier::Invalid)
        .map(|f| f.modifier)
        .collect()
}

fn offered(modifier: Modifier, offers: &[u64]) -> bool {
    modifier != Modifier::Invalid && offers.contains(&u64::from(modifier))
}

pub(super) fn layouts(renderer: &GlesRenderer) -> Vec<Modifier> {
    if !renderer.capabilities().contains(&Capability::ExportFence)
        || !renderer
            .egl_context()
            .display()
            .extensions()
            .iter()
            .any(|e| e == "EGL_KHR_fence_sync")
    {
        return Vec::new();
    }
    eligible(renderer.egl_context().dmabuf_render_formats().iter())
}

impl Pool<Dmabuf> {
    pub(super) fn acquire(
        &mut self,
        peer: &Rc<Subscription>,
        offers: &[u64],
        prepared: &mut Option<Preparation<Dmabuf>>,
        renderer: &GlesRenderer,
        allocator: &mut GbmAllocator<DrmDeviceFd>,
        size: [i32; 2],
    ) -> io::Result<Dmabuf> {
        let compatible = |buf: &Dmabuf| {
            buf.size() == <(i32, i32)>::from(size).into() && offered(buf.format().modifier, offers)
        };
        self.take(
            peer,
            |buf| compatible(buf) && writable(buf),
            || {
                let warm = prepared.as_mut().map_or(Ok(None), |p| p.take(compatible))?;
                let preallocated = warm.is_some();
                let buffer = if let Some(buffer) = warm {
                    buffer
                } else {
                    // A different desktop may import only a subset of our layouts.
                    *prepared = None;
                    let mut choices = layouts(renderer);
                    choices.retain(|m| offered(*m, offers));
                    allocate(allocator, size, &choices)?
                };
                let modifier = u64::from(buffer.format().modifier);
                tracing::info!(
                    head = peer.head,
                    modifier,
                    preallocated,
                    "wallpaper DMA target"
                );
                Ok(buffer)
            },
        )
    }
}

// wl_buffer.release can precede completion of implicit GPU reads. Check
// the reservation fences without stalling the host's render queue.
fn writable(buffer: &Dmabuf) -> bool {
    let mut fds = [PollFd::new(
        buffer.handles().next().unwrap(),
        PollFlags::POLLOUT,
    )];
    poll(&mut fds, 0_u8).is_ok_and(|n| n == 1 && fds[0].revents() == Some(PollFlags::POLLOUT))
}

pub(super) fn allocate(
    allocator: &mut GbmAllocator<DrmDeviceFd>,
    [w, h]: [i32; 2],
    modifiers: &[Modifier],
) -> io::Result<Dmabuf> {
    // Some tiled formats require an auxiliary compression plane. Keep
    // unknown counts eligible, then check the actual BO in all cases.
    let modifiers: Vec<_> = modifiers.iter().copied().filter(|m| {
        !matches!(allocator.as_ref().format_modifier_plane_count(wire::FORMAT, *m), Some(n) if n > 1)
    }).collect();
    if modifiers.is_empty() || wire::length(w, h).is_none() {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let bo =
        allocator.create_buffer(w.unsigned_abs(), h.unsigned_abs(), wire::FORMAT, &modifiers)?;
    let format = bo.format();
    // GBM can silently retry with implicit modifiers. Check the actual
    // allocation, including rejecting auxiliary planes and nonzero offsets.
    if bo.plane_count() != 1
        || format.code != wire::FORMAT
        || !modifiers.contains(&format.modifier)
        || bo.size() != (w, h).into()
    {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let buffer = bo.export().map_err(io::Error::other)?;
    let fd = buffer.handles().next().ok_or(io::ErrorKind::InvalidData)?;
    let bytes = u64::try_from(fstat(fd)?.st_size).map_err(io::Error::other)?;
    if buffer.format() != format
        || buffer.num_planes() != 1
        || buffer.offsets().next() != Some(0)
        || !buffer
            .strides()
            .next()
            .is_some_and(|stride| wire::valid_plane([w, h], stride, bytes))
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_common_renderable_layouts_are_allocated() {
        let tiled = 0x0300_0000_00e0_8014;
        let formats = [
            Format {
                code: wire::FORMAT,
                modifier: Modifier::from(tiled),
            },
            Format {
                code: wire::FORMAT,
                modifier: Modifier::Invalid,
            },
            Format {
                code: smithay::backend::allocator::Fourcc::Argb8888,
                modifier: Modifier::Linear,
            },
        ];
        let candidates = eligible(formats.iter());
        assert_eq!(candidates, [Modifier::from(tiled)]);
        assert!(!offered(candidates[0], &[0]));
        assert!(offered(candidates[0], &[0, tiled]));
        assert!(!offered(Modifier::Invalid, &[u64::from(Modifier::Invalid)]));
    }

    #[test]
    fn cold_targets_are_consumed_once_without_waiting() {
        let (mut cold, tx) = Preparation::new();
        assert_eq!(
            cold.take(|_| true).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        tx.send(1).unwrap();
        tx.send(2).unwrap();
        assert_eq!(cold.take(|n| *n == 2).unwrap(), Some(2));
        drop(tx);
        assert_eq!(cold.take(|_| true).unwrap(), None);
        let (cold, tx) = Preparation::new();
        drop(cold);
        assert!(tx.send(3).is_err());
    }

    #[test]
    fn bounded_until_matching_release_and_gpu_readiness() {
        let mut pool = Pool::default();
        let peer = Subscription::new(7, 0);
        let other = Subscription::new(7, 0);
        let never = || panic!("pool exhausted");
        for id in 1..=2 {
            let buffer = pool.take(&peer, |_| true, || Ok(id)).unwrap();
            pool.publish(&peer, id, buffer);
        }
        pool.release(&other, 1);
        pool.release(&peer, 99);
        assert!(pool.take(&peer, |_| true, never).is_err());
        pool.release(&peer, 2);
        assert!(pool.take(&peer, |_| false, never).is_err());
        assert!(pool.take(&other, |_| true, never).is_err());
        let buffer = pool.take(&peer, |_| true, never).unwrap();
        assert_eq!(buffer, 2);
        pool.publish(&peer, 3, buffer);
        pool.release(&peer, 2);
        assert!(pool.take(&peer, |_| true, never).is_err());
    }

    #[test]
    fn retire_on_disconnect_switch_and_lock() {
        let mut pool = Pool::default();
        let peer = Subscription::new(7, 0);
        pool.publish(&peer, 1, 10);
        pool.retain(8);
        assert!(pool.0.is_empty());
        pool.publish(&peer, 2, 20);
        drop(peer);
        pool.retain(7);
        assert!(pool.0.is_empty());
        let resumed = Subscription::new(7, 0);
        let stale = resumed.next_lease().unwrap();
        pool.publish(&resumed, stale, 30);
        drop(pool);
        let mut fresh = Pool::default();
        fresh.publish(&resumed, resumed.next_lease().unwrap(), 40);
        fresh.release(&resumed, stale);
        assert_eq!(fresh.take(&resumed, |_| true, || Ok(50)).unwrap(), 50);
    }
}
