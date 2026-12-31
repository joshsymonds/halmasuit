//! Lifecycle audition owns no draft. A local clock loops one incoming edge
//! or keeps the selected state alive, independently of scenario playback.
use super::story::history::{Action, History};
use serde_json::Value;
use std::{io,time::Duration};

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct Selection{
    pub from:Option<usize>,
    pub row:usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backdrop::studio::{document::Document,journey};
    use serde_json::json;

    #[test]
    fn looping_an_edited_resume_leaves_the_recording_alone()->io::Result<()>{
        let mut doc=Document::simulator(None)?;
        doc.edit(2,&json!({"op":"turn","phase":"unlock","ms":750}))?;
        let before=doc.draft().clone();
        let mut clip=Clip::new(doc.draft(),Selection{from:Some(4),row:5})?;
        assert_eq!(clip.history.events().last().unwrap().action,Action::Unlock);
        assert_eq!(clip.history.through(clip.ms())?.last().unwrap().action,Action::Lock);
        let start=clip.ms();
        clip.tick(Duration::from_millis(800));
        assert_eq!(clip.history.through(clip.ms())?.last().unwrap().action,Action::Unlock);
        clip.tick(Duration::from_millis(950));
        assert_eq!(clip.ms().to_bits(),start.to_bits());
        assert_eq!(journey::cursor(doc.draft()).to_bits(),8500_f64.to_bits());
        assert_eq!(doc.draft(),&before);
        doc.edit(2,&json!({"op":"undo"}))?;
        assert!(!doc.dirty());
        Ok(())
    }
}
