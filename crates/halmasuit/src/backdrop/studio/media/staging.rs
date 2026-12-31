//! Hold only the exact samples needed to finish one presentation. A retry
//! starts at the first layer, so evicting a required sample can livelock.
//! Repeated visits to one PTS share a sample, even across loop boundaries.
use super::{BATCH_BYTES, Frame, RgbaImage, io};
use std::{fs::File, os::unix::fs::FileExt};

#[derive(Default)]
pub(super) struct Staging {
    resident: usize,
    spill: Option<File>,
    offset: u64,
}

pub(super) enum Sample {
    Resident(Frame),
    Disk {
        offset: u64,
        size: (u32, u32),
        bytes: usize,
    },
}

impl Staging {
    pub fn store(&mut self, frame: &Frame) -> io::Result<Sample> {
        let bytes = frame.as_raw().len();
        if self.resident + bytes <= 2 * BATCH_BYTES {
            self.resident += bytes;
            return Ok(Sample::Resident(frame.clone()));
        }
        if self.spill.is_none() {
            self.spill = Some(tempfile::tempfile()?);
        }
        let offset = self.offset;
        self.spill
            .as_ref()
            .unwrap()
            .write_all_at(frame.as_raw(), offset)?;
        self.offset += u64::try_from(bytes).map_err(io::Error::other)?;
        Ok(Sample::Disk {
            offset,
            size: frame.dimensions(),
            bytes,
        })
    }

    pub fn load(&self, sample: &Sample) -> io::Result<Frame> {
        match *sample {
            Sample::Resident(ref frame) => Ok(frame.clone()),
            Sample::Disk {
                offset,
                size: (w, h),
                bytes,
            } => {
                let mut raw = vec![0; bytes];
                self.spill
                    .as_ref()
                    .unwrap()
                    .read_exact_at(&mut raw, offset)?;
                Ok(Frame::new(
                    RgbaImage::from_raw(w, h, raw).ok_or_else(super::invalid)?,
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backdrop::studio::media::Media;

    #[test]
    fn evicted_batches_survive_exact_retry_until_seek() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = super::super::tests::fixture(
            dir.path(),
            "deep.mkv",
            "testsrc=size=32x24:rate=20:duration=3",
        );
        let mut media = Media::default();
        media.begin(3000., |_| true);
        // Exercise spill without allocating a full 64 MiB in the test.
        media.staging.resident = 2 * BATCH_BYTES;
        let times = [50., 900., 1800., 2700.];
        let reference = times.map(|ms| media.frame(2, &path, ms, false, true).unwrap());
        assert!(media.staging.spill.is_some());
        assert_eq!(media.clips.len(), 1);
        assert_eq!(media.clips[&2].batches.len(), 2);
        media.set_poll_exact(true);
        for (ms, frame) in times.into_iter().zip(reference) {
            assert_eq!(media.frame(2, &path, ms, false, true)?, frame);
        }
        media.begin(0., |_| true);
        assert!(media.staging.spill.is_none());
        assert!(media.clips[&2].samples.is_empty());
        Ok(())
    }
}
