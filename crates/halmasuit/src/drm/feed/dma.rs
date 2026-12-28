//! A slot is either here (leased or released) or exclusively owned by
//! Feed while drawing / waiting for its fence. Never move a slot between
//! subscriptions: the receiver can keep a writable fd indefinitely.

use std::io;
use std::rc::{Rc, Weak};

use halmasuit::wallpaper_wire as wire;
use nix::poll::{PollFd, PollFlags, poll};
use smithay::backend::allocator::dmabuf::{AsDmabuf, Dmabuf};
use smithay::backend::allocator::gbm::GbmAllocator;
use smithay::backend::allocator::{Allocator, Buffer, Format, Modifier};
use smithay::backend::drm::DrmDeviceFd;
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
            return Err(io::ErrorKind::WouldBlock.into());
        }
        allocate()
    }
}

impl Pool<Dmabuf> {
    pub(super) fn acquire(
        &mut self,
        peer: &Rc<Subscription>,
        renderer: &GlesRenderer,
        allocator: &mut GbmAllocator<DrmDeviceFd>,
        size: [i32; 2],
    ) -> io::Result<Dmabuf> {
        self.take(peer, writable, || allocate(renderer, allocator, size))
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

fn allocate(
    renderer: &GlesRenderer,
    allocator: &mut GbmAllocator<DrmDeviceFd>,
    [w, h]: [i32; 2],
) -> io::Result<Dmabuf> {
    let format = Format {
        code: wire::FORMAT,
        modifier: Modifier::Linear,
    };
    if !renderer.capabilities().contains(&Capability::ExportFence)
        || !renderer
            .egl_context()
            .display()
            .extensions()
            .iter()
            .any(|e| e == "EGL_KHR_fence_sync")
        || !renderer
            .egl_context()
            .dmabuf_render_formats()
            .contains(&format)
        || wire::length(w, h).is_none()
    {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let bo = allocator.create_buffer(
        w.unsigned_abs(),
        h.unsigned_abs(),
        format.code,
        &[format.modifier],
    )?;
    // GBM can silently retry with implicit modifiers. Check the actual
    // allocation, including rejecting auxiliary planes and nonzero offsets.
    if bo.plane_count() != 1 || bo.format() != format || bo.size() != (w, h).into() {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let buffer = bo.export().map_err(io::Error::other)?;
    let fd = buffer.handles().next().ok_or(io::ErrorKind::InvalidData)?;
    let bytes = u64::try_from(fstat(fd)?.st_size).map_err(io::Error::other)?;
    if buffer.num_planes() != 1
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
