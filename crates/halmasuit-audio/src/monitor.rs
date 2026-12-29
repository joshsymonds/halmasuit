//! One passive monitor of a named sink. The caller supplies a connected
//! private graph, the interleaved format and a nonblocking consumer.
//! No seat policy, activation protocol or hardware access here.

use std::{io::Cursor, os::fd::OwnedFd};

use pipewire::{
    context::ContextRc,
    main_loop::MainLoopRc,
    properties::properties,
    spa::{
        buffer::Data,
        param::{ParamType, audio::AudioInfoRaw},
        pod::{Object, Pod, Value, serialize::PodSerializer},
        utils::{Direction, SpaTypes},
    },
    stream::{StreamBox, StreamFlags, StreamState},
};

use crate::Result;

pub struct Monitor<'a> {
    pub sink: &'a str,
    pub format: AudioInfoRaw,
    pub stride: i32,
    pub latency: &'a str,
}

impl Monitor<'_> {
    pub fn run(
        self,
        event_loop: &MainLoopRc,
        graph: OwnedFd,
        mut consume: impl FnMut(&[u8]) -> bool + 'static,
    ) -> Result<()> {
        let context = ContextRc::new(event_loop, None)?;
        let core = context.connect_fd_rc(graph, None)?;
        let stop = event_loop.clone();
        let _errors = core
            .add_listener_local()
            .error(move |_, _, _, message| {
                eprintln!("PipeWire error {message}");
                stop.quit();
            })
            .register();

        let properties = properties! {
            "media.type" => "Audio",
            "media.category" => "Capture",
            "stream.capture.sink" => "true",
            "target.object" => self.sink,
            "node.dont-fallback" => "true",
            "node.dont-move" => "true",
            "node.passive" => "true",
            "node.latency" => self.latency,
        };
        let stream = StreamBox::new(&core, "Halmasuit playback monitor", properties)?;
        let on_state = event_loop.clone();
        let on_data = event_loop.clone();
        let _listener = stream
            .add_local_listener::<()>()
            .state_changed(move |_, (), _, state| match state {
                StreamState::Error(message) => {
                    eprintln!("PipeWire stream error {message}");
                    on_state.quit();
                }
                StreamState::Unconnected => on_state.quit(),
                _ => {}
            })
            .process(move |stream, ()| {
                // Buffer returns to PipeWire on drop, even on a blocked socket.
                let Some(mut buffer) = stream.dequeue_buffer() else {
                    return;
                };
                if let [plane] = buffer.datas_mut()
                    && let Some(samples) = interleaved(plane, self.stride)
                    && !consume(samples)
                {
                    on_data.quit();
                }
            })
            .register()?;

        let format = Value::Object(Object {
            type_: SpaTypes::ObjectParamFormat.as_raw(),
            id: ParamType::EnumFormat.as_raw(),
            properties: self.format.into(),
        });
        let (bytes, _) = PodSerializer::serialize(Cursor::new(Vec::new()), &format)
            .map_err(|_| "cannot encode PipeWire format")?;
        let pod = Pod::from_bytes(bytes.get_ref()).ok_or("invalid PipeWire format")?;
        // Keep process() on this loop. No socket calls on the RT data thread.
        stream.connect(
            Direction::Input,
            None,
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::DONT_RECONNECT,
            &mut [pod],
        )?;
        event_loop.run();
        Ok(())
    }
}

fn interleaved(plane: &mut Data, stride: i32) -> Option<&[u8]> {
    let chunk = plane.chunk();
    // Avoid forwarding stale storage for empty or corrupt chunks. Some
    // producers leave stride unspecified for contiguous audio.
    if !chunk.flags().is_empty() || chunk.stride() != 0 && chunk.stride() != stride {
        return None;
    }
    let offset = usize::try_from(chunk.offset()).ok()?;
    let size = usize::try_from(chunk.size()).ok()?;
    let end = offset.checked_add(size)?;
    plane.data()?.get(offset..end)
}
