//! Exercise the production export, fd transfer and import without a seat.
use std::os::fd::OwnedFd;

use smithay::backend::allocator::Modifier;
use smithay::backend::allocator::dmabuf::DmabufFlags;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::drm::{DrmDeviceFd, DrmNode, NodeType};
use smithay::backend::renderer::ImportDma;
use smithay::utils::DeviceFd;

use super::{
    Dmabuf, Duration, Feed, File, GlesRenderer, Instant, Kind, Output, Pixels, Rc, SceneElement,
    Subscription, TextureBuffer, TextureRenderElement, Transform, UnixStream, dma, io, wire,
};

pub struct Probe {
    allocator: GbmAllocator<DrmDeviceFd>,
    peer: Rc<Subscription>,
    feed: Feed,
    offers: Vec<u64>,
}

impl Probe {
    pub(crate) fn open() -> io::Result<(GlesRenderer, Self)> {
        let node = std::env::var_os("HALMASUIT_PREVIEW_RENDER_NODE")
            .ok_or_else(|| io::Error::other("set HALMASUIT_PREVIEW_RENDER_NODE"))?;
        let fd = File::options().read(true).write(true).open(node)?;
        if DrmNode::from_file(&fd).map_err(io::Error::other)?.ty() != NodeType::Render {
            return Err(io::Error::other("expected a DRM render node"));
        }
        let device = GbmDevice::new(DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(fd))))?;
        let renderer = crate::drm::create_renderer(device.clone())?;
        let offers = dma::layouts(&renderer).into_iter().map(u64::from).collect();
        Ok((
            renderer,
            Self {
                allocator: GbmAllocator::new(device, GbmBufferFlags::RENDERING),
                peer: Subscription::new(std::process::id(), 0),
                feed: Feed::default(),
                offers,
            },
        ))
    }

    pub(crate) fn transfer(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &Output,
        source: SceneElement,
    ) -> io::Result<Vec<u8>> {
        let size = crate::desktop::viewport(output).size;
        let dims = [size.w, size.h];
        if self.feed.prepared.is_none() {
            let (mut targets, tx) = dma::Preparation::new();
            let buffer = dma::allocate(&mut self.allocator, dims, &dma::layouts(renderer))?;
            tx.send(buffer).map_err(io::Error::other)?;
            if !targets.prime(renderer) {
                return Err(io::Error::other("no target to prime"));
            }
            self.feed.prepared = Some(targets);
        }
        let buffer = self.feed.pool.acquire(
            &self.peer,
            &self.offers,
            &mut self.feed.prepared,
            renderer,
            &mut self.allocator,
            dims,
        )?;
        self.feed.target = Some(buffer);
        self.feed.requested = true;
        self.feed.sample(renderer, output, source, true, None);
        if !matches!(self.feed.pending, Some((Pixels::Dma(_), _, _))) {
            return Err(io::Error::other("DMA draw failed"));
        }
        let (tx, rx) = UnixStream::pair()?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while !self.feed.ready(renderer, &self.peer, &tx)? {
            if Instant::now() > deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let (file, wire::Frame::Dma(plane)) = wire::receive_frame(&rx, dims, &self.offers)? else {
            return Err(io::Error::other("expected DMA frame"));
        };
        let mut builder = Dmabuf::builder(
            (size.w, size.h),
            wire::FORMAT,
            Modifier::from(plane.modifier),
            DmabufFlags::empty(),
        );
        builder.add_plane(OwnedFd::from(file), 0, plane.stride);
        let imported = builder.build().ok_or(io::ErrorKind::InvalidData)?;
        let texture = renderer
            .import_dmabuf(&imported, None)
            .map_err(io::Error::other)?;
        eprintln!(
            "DMA round trip, modifier {:#x}, stride {}",
            plane.modifier, plane.stride
        );
        let buffer = TextureBuffer::from_texture(renderer, texture, 1, Transform::Normal, None);
        let element = SceneElement::Wallpaper(TextureRenderElement::from_texture_buffer(
            (0., 0.),
            &buffer,
            None,
            None,
            None,
            Kind::Unspecified,
        ));
        let (pixels, _, _) = crate::offscreen::read_frame_rgba(
            renderer,
            output,
            &[element],
            smithay::backend::renderer::Color32F::BLACK,
        )?;
        self.feed.pool.release(&self.peer, plane.lease);
        Ok(pixels)
    }
}
