//! Live Lifecycle preview. The caller owns the preview clock and history.
use super::{History, RenderState, Scene, Value, io};
use smithay::backend::renderer::gles::GlesTexture;

impl Scene {
    pub(in super::super) fn audition(
        &mut self,
        draft: &Value,
        history: &History,
        ms: f64,
        layout: [u32; 3],
    ) -> io::Result<()> {
        self.audition
            .draw_history(&mut self.gpu, draft, history, ms, layout, false)
    }

    pub(in super::super) fn audition_textures(&self) -> Vec<u32> {
        self.audition
            .front
            .iter()
            .map(GlesTexture::tex_id)
            .collect()
    }

    pub(in super::super) fn clear_audition(&mut self) {
        self.audition = RenderState::default();
    }
}
