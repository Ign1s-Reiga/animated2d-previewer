//! Bringing another character on show while the present one keeps moving: it is
//! read on another thread, then uploaded a part at a time.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::Duration;

use a2d_core::LoadReport;
use a2d_render::{RenderError, TextureUpload};

use crate::state::{ModelEntry, ViewerState};
use crate::viewer::{keep, take_kept, LoadedModel, Viewer, ViewerError};

/// The host's opener: of packages and of whatever else it can make a model of,
/// all of which it marks [`LoadedModel::reopenable`]. It runs on a thread that may
/// outlive the viewer, so it cannot borrow anything.
pub type OpenPackage = fn(&Path, &mut LoadReport) -> Result<LoadedModel, ViewerError>;

/// What a [`Switch::step`] came to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// The wanted character is on show and active now.
    Shown,
    /// This one cannot be shown. The next is tried, if there is one.
    Failed(usize),
}

/// A character on its way to the GPU, to be shown next.
struct Incoming {
    index: usize,
    model: LoadedModel,
    upload: TextureUpload,
}

/// The way from picking a character to seeing it.
pub(crate) struct Switch {
    open: OpenPackage,
    /// Models held in memory and not on show; those that cannot be read again.
    kept: Vec<LoadedModel>,
    reader: Reader,
    /// The characters to show, by index: the first, or where that one cannot be
    /// shown, the next.
    wanted: VecDeque<usize>,
    /// The first of them once it is read.
    incoming: Option<Incoming>,
}

impl Switch {
    pub fn new(open: OpenPackage, kept: Vec<LoadedModel>) -> Switch {
        Switch { open, kept, reader: Reader::default(), wanted: VecDeque::new(), incoming: None }
    }

    /// Asks for the first of `indexes` that can be shown, in place of what was
    /// asked for before.
    pub fn want(&mut self, indexes: impl IntoIterator<Item = usize>) {
        self.wanted = indexes.into_iter().collect();
    }

    /// Does not show this one after all.
    pub fn no_longer_want(&mut self, index: usize) {
        self.wanted.retain(|wanted| *wanted != index);
    }

    /// The character on its way, by index.
    pub fn wanted(&self) -> Option<usize> {
        self.wanted.front().copied()
    }

    pub fn is_uploading(&self) -> bool {
        self.incoming.is_some()
    }

    /// Begins again with the character being uploaded, if there is one.
    pub fn start_over(&mut self) {
        if let Some(incoming) = self.incoming.take() {
            keep(&mut self.kept, incoming.model);
        }
    }

    /// Gives up the character being uploaded, if there is one, and returns its
    /// index if it is still wanted. The next is tried, if there is one.
    pub fn give_up_upload(&mut self) -> Option<usize> {
        let incoming = self.incoming.take()?;
        keep(&mut self.kept, incoming.model);
        if self.wanted() != Some(incoming.index) {
            return None; // another was picked meanwhile
        }
        self.wanted.pop_front()
    }

    /// Opens a character that was on show before, and waits for it. What there is
    /// to say about it was said then.
    pub fn open_again(&mut self, package: &Path) -> Result<LoadedModel, ViewerError> {
        if let Some(model) = take_kept(&mut self.kept, package) {
            return Ok(model);
        }
        let mut reader = Reader::default(); // where a panic does no harm
        loop {
            if let Some((opened, _)) = reader.read(Some(package), self.open) {
                return opened;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Goes on with the wanted character. To be called between two frames; it
    /// never waits.
    pub fn step(&mut self, state: &mut ViewerState, viewer: &mut Viewer, report: &mut LoadReport) -> Option<Step> {
        let wanted = self.wanted().filter(|index| *index != state.active_index());
        if let Some(incoming) = self.incoming.take_if(|incoming| Some(incoming.index) != wanted) {
            keep(&mut self.kept, incoming.model);
        }
        let Some((index, entry)) = wanted.and_then(|index| Some((index, state.models().get(index)?))) else {
            // It is on show, or none of them could be.
            self.wanted.clear();
            self.reader.read(None, self.open);
            return None;
        };
        match self.go_on(index, &entry.package, viewer, report) {
            Ok(None) => None,
            Ok(Some(entry)) => {
                self.wanted.clear();
                state.select_model(index);
                state.set_active_entry(entry);
                Some(Step::Shown)
            }
            Err(e) => {
                self.wanted.pop_front();
                report.note(format!("could not switch to {}: {e}", entry.display_name));
                Some(Step::Failed(index))
            }
        }
    }

    /// Reads the character `index`, or uploads a part of it, or shows it, whichever
    /// is next. Returns its entry once it is on show.
    fn go_on(
        &mut self,
        index: usize,
        package: &Path,
        viewer: &mut Viewer,
        report: &mut LoadReport,
    ) -> Result<Option<ModelEntry>, ViewerError> {
        let Some(mut incoming) = self.incoming.take() else {
            let model = match take_kept(&mut self.kept, package) {
                Some(model) => model,
                None => {
                    let Some((opened, notes)) = self.reader.read(Some(package), self.open) else { return Ok(None) };
                    for note in notes.warnings() {
                        report.note(format!("{}: {note}", package.display()));
                    }
                    opened?
                }
            };
            return match viewer.begin_upload(&model) {
                Ok(upload) => {
                    self.incoming = Some(Incoming { index, model, upload });
                    Ok(None)
                }
                Err(e) => {
                    keep(&mut self.kept, model);
                    Err(e)
                }
            };
        };
        if !viewer.go_on_uploading(&incoming.model, &mut incoming.upload) {
            self.incoming = Some(incoming);
            return Ok(None);
        }
        let Incoming { mut model, upload, .. } = incoming;
        let entry = model.entry();
        let shown = viewer.show(&mut model, upload);
        // The one shown before, or on an error the one just uploaded.
        keep(&mut self.kept, model);
        shown.map(|()| Some(entry))
    }
}

/// What came of reading a package, and what there is to say about it.
type Read = (Result<LoadedModel, ViewerError>, LoadReport);

/// Reads one package at a time: each can take hundreds of megabytes.
#[derive(Default)]
struct Reader {
    reading: Option<(PathBuf, JoinHandle<Read>)>,
}

impl Reader {
    /// What came of reading the `wanted` package, or `None` until that is known.
    /// To be called again and again; it never waits. One read before for
    /// something else is dropped once it is through, and only then is `wanted`
    /// begun.
    fn read(&mut self, wanted: Option<&Path>, open: OpenPackage) -> Option<Read> {
        if let Some((path, thread)) = self.reading.take_if(|(_, thread)| thread.is_finished()) {
            if wanted == Some(path.as_path()) {
                // A panic has said why. Raised again here it would freeze the
                // window: the event loop holds it back until the next message.
                return Some(thread.join().unwrap_or_else(|_| (Err(ViewerError::NotOpened(path)), LoadReport::new())));
            }
        }
        if self.reading.is_some() {
            return None;
        }
        let path = wanted?.to_path_buf();
        let its = path.clone();
        let read = move || {
            let mut report = LoadReport::new();
            (open(&its, &mut report), report)
        };
        match std::thread::Builder::new().spawn(read) {
            Ok(thread) => self.reading = Some((path, thread)),
            Err(e) => {
                let e = RenderError::Unsupported(format!("no thread to read it on: {e}"));
                return Some((Err(e.into()), LoadReport::new()));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Instant;

    use a2d_core::ir::spine::SpineIr;
    use a2d_render::{GpuContext, Rgba8Image};
    use a2d_runtime::GenericSpineModel;

    use crate::Config;

    use super::*;

    /// Opens everything but "broken" and "panics", and notes the name.
    fn open(path: &Path, report: &mut LoadReport) -> Result<LoadedModel, ViewerError> {
        report.note(format!("read {}", path.display()));
        match path.file_name().and_then(|name| name.to_str()) {
            Some("broken") => Err(ViewerError::NotOpened(path.into())),
            Some("panics") => panic!("on purpose"),
            _ => Ok(built(path).reopenable()),
        }
    }

    /// A model with three pages, which take a step each to upload.
    fn built(path: &Path) -> LoadedModel {
        let page = |name: &str| (name.to_string(), Some(Rgba8Image::solid(2, 2, [255; 4])), false, Default::default());
        // The viewer makes the path absolute.
        let name = path.file_name().unwrap().to_string_lossy();
        let model = Box::new(GenericSpineModel::load(Arc::new(SpineIr::default()), name));
        LoadedModel::from_parts(path, model, ["a", "b", "c"].map(page).into(), &mut LoadReport::new())
    }

    fn wait_for(reader: &mut Reader, path: &str, open: OpenPackage) -> Read {
        let start = Instant::now();
        loop {
            if let Some(read) = reader.read(Some(Path::new(path)), open) {
                return read;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "{path} was never read");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn what_was_read_comes_with_its_notes_and_can_be_opened_again() {
        let mut reader = Reader::default();
        let (model, report) = wait_for(&mut reader, "a", open);
        assert!(model.unwrap().entry().reopenable);
        assert_eq!(report.warnings()[0].to_string(), "read a");
        let (model, report) = wait_for(&mut reader, "broken", open);
        assert!(matches!(model, Err(ViewerError::NotOpened(_))));
        assert_eq!(report.warnings()[0].to_string(), "read broken");
        let (model, _) = wait_for(&mut reader, "panics", open);
        assert!(matches!(model, Err(ViewerError::NotOpened(_))), "a failure like any other");
        assert!(reader.reading.is_none());
    }

    #[test]
    fn one_is_read_at_a_time_and_what_is_no_longer_wanted_is_dropped() {
        static BEGUN: AtomicUsize = AtomicUsize::new(0);
        static MAY_END: AtomicUsize = AtomicUsize::new(0);
        fn slow(path: &Path, report: &mut LoadReport) -> Result<LoadedModel, ViewerError> {
            let turn = BEGUN.fetch_add(1, Ordering::SeqCst);
            let start = Instant::now();
            while MAY_END.load(Ordering::SeqCst) <= turn && start.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(1));
            }
            open(path, report)
        }
        let mut reader = Reader::default();
        for wanted in ["a", "b", "c"] {
            assert!(reader.read(Some(Path::new(wanted)), slow).is_none());
        }
        assert!(reader.read(None, slow).is_none());
        let start = Instant::now();
        while BEGUN.load(Ordering::SeqCst) == 0 && start.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(1));
        }
        // Time for a second one to begin, if it wrongly did.
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(BEGUN.load(Ordering::SeqCst), 1, "only the first was begun");

        MAY_END.store(2, Ordering::SeqCst);
        let (_, report) = wait_for(&mut reader, "c", slow);
        assert_eq!(report.warnings()[0].to_string(), "read c");
        assert_eq!(BEGUN.load(Ordering::SeqCst), 2, "\"b\" was never begun");

        // Wanted by nobody: gone once it is through, and nothing new begins.
        MAY_END.store(3, Ordering::SeqCst);
        assert!(reader.read(Some(Path::new("d")), slow).is_none());
        let start = Instant::now();
        while reader.reading.is_some() && start.elapsed() < Duration::from_secs(20) {
            assert!(reader.read(None, slow).is_none());
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(reader.reading.is_none());
        assert_eq!(BEGUN.load(Ordering::SeqCst), 3);
    }

    /// A viewer showing the first of `names`. Those in `held` are kept in memory.
    struct Bench {
        switch: Switch,
        state: ViewerState,
        viewer: Viewer,
        report: LoadReport,
    }

    impl Bench {
        fn new(names: &[&str], held: &[&str]) -> Option<Bench> {
            let gpu = match GpuContext::headless() {
                Ok(gpu) => gpu,
                Err(e) if std::env::var("A2D_REQUIRE_GPU").is_ok() => panic!("no GPU adapter: {e}"),
                Err(_) => return None,
            };
            let mut models: Vec<_> = names
                .iter()
                .map(|name| {
                    let model = built(Path::new(name));
                    if held.contains(name) {
                        model
                    } else {
                        model.reopenable()
                    }
                })
                .collect();
            let state = ViewerState::from_config(&Config::default(), models.iter().map(LoadedModel::entry).collect());
            let viewer = Viewer::new(gpu, models.remove(0)).unwrap();
            let mut kept = Vec::new();
            models.into_iter().for_each(|model| keep(&mut kept, model));
            Some(Bench { switch: Switch::new(open, kept), state, viewer, report: LoadReport::new() })
        }

        fn step(&mut self) -> Option<Step> {
            self.switch.step(&mut self.state, &mut self.viewer, &mut self.report)
        }

        /// Goes on until something has come of it.
        fn result(&mut self) -> Step {
            let start = Instant::now();
            loop {
                if let Some(step) = self.step() {
                    return step;
                }
                assert!(self.switch.wanted().is_some() && start.elapsed() < Duration::from_secs(20), "nothing came");
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        /// Goes on until the wanted one is being uploaded.
        fn upload(&mut self) {
            let start = Instant::now();
            while !self.switch.is_uploading() {
                assert_eq!(self.step(), None);
                assert!(start.elapsed() < Duration::from_secs(20), "never read");
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(self.step(), None, "one page of three");
        }

        fn shown(&self) -> (usize, String) {
            let name = self.viewer.active().model.display_name().to_string();
            (self.state.active_index(), name)
        }
    }

    #[test]
    fn the_wanted_character_is_shown_and_one_that_fails_is_stepped_over() {
        let Some(mut bench) = Bench::new(&["a", "broken", "panics", "d"], &[]) else { return };
        assert_eq!(bench.step(), None, "nothing is wanted");
        bench.switch.want([1, 2, 3]);
        assert_eq!(bench.result(), Step::Failed(1));
        assert_eq!(bench.shown(), (0, "a".into()));
        assert_eq!(bench.result(), Step::Failed(2));
        assert_eq!(bench.result(), Step::Shown);
        assert_eq!(bench.shown(), (3, "d".into()));
        assert_eq!(bench.switch.wanted(), None);
        let notes: Vec<_> = bench.report.warnings().iter().map(ToString::to_string).collect();
        assert_eq!(notes.iter().filter(|note| note.starts_with("could not switch to")).count(), 2, "{notes:?}");

        // The last hope failing ends it, too.
        bench.switch.want([1]);
        assert_eq!(bench.result(), Step::Failed(1));
        assert_eq!((bench.step(), bench.switch.wanted()), (None, None));
        assert_eq!(bench.shown(), (3, "d".into()));

        // One taken off the list meanwhile is not shown in place of it.
        bench.switch.want([1, 0]);
        bench.switch.no_longer_want(0);
        assert_eq!(bench.result(), Step::Failed(1));
        assert_eq!((bench.step(), bench.switch.wanted()), (None, None));
    }

    #[test]
    fn a_later_pick_replaces_one_on_its_way_and_a_held_model_is_never_lost() {
        let Some(mut bench) = Bench::new(&["a", "b", "held"], &["held"]) else { return };
        // Given up during its upload, for another and for the one on show.
        for instead in [1, 0] {
            bench.switch.want([2]);
            bench.upload();
            bench.switch.want([instead]);
            bench.step();
            assert_eq!(bench.switch.kept.len(), 1, "set aside for {instead}");
            if instead == 1 {
                assert_eq!(bench.result(), Step::Shown);
                assert_eq!(bench.shown(), (1, "b".into()));
                bench.switch.want([0]);
                assert_eq!(bench.result(), Step::Shown);
            }
            assert_eq!((bench.shown(), bench.switch.wanted()), ((0, "a".into()), None));
        }
        // What nobody wants any more does not stay in memory once it is read.
        bench.switch.want([1]);
        assert_eq!(bench.step(), None);
        bench.switch.want([0]);
        let start = Instant::now();
        while bench.switch.reader.reading.is_some() {
            assert_eq!(bench.step(), None);
            assert!(start.elapsed() < Duration::from_secs(20), "it is still held");
            std::thread::sleep(Duration::from_millis(1));
        }
        // Neither is it lost with the graphics device, and the next one is tried.
        bench.switch.want([2, 1]);
        bench.upload();
        assert_eq!(bench.switch.give_up_upload(), Some(2));
        assert_eq!((bench.switch.is_uploading(), bench.switch.wanted()), (false, Some(1)));
        assert_eq!(bench.switch.give_up_upload(), None);
        // One picked during the upload is not what is given up.
        bench.upload();
        bench.switch.want([2]);
        assert_eq!(bench.switch.give_up_upload(), None);
        assert_eq!((bench.switch.is_uploading(), bench.switch.wanted()), (false, Some(2)));
        for (index, name, held) in [(1, "b", 1), (2, "held", 0)] {
            let package = bench.state.models()[index].package.clone();
            let again = bench.switch.open_again(&package).unwrap();
            assert_eq!((again.entry().display_name.as_str(), bench.switch.kept.len()), (name, held));
            keep(&mut bench.switch.kept, again);
        }
        assert!(matches!(bench.switch.open_again(Path::new("panics")), Err(ViewerError::NotOpened(_))));
        bench.switch.want([0]);
        assert_eq!(bench.step(), None);
        // On show it is not among them, and afterwards it is again.
        for (index, held) in [(2, 0), (0, 1), (2, 0)] {
            bench.switch.want([index]);
            assert_eq!(bench.result(), Step::Shown);
            assert_eq!((bench.state.active_index(), bench.switch.kept.len()), (index, held));
        }
        // Begun again it is shown all the same, whether it is read again or held.
        for (index, held) in [(1, 0), (2, 1)] {
            bench.switch.want([index]);
            bench.upload();
            bench.switch.start_over();
            let state = (bench.switch.is_uploading(), bench.switch.wanted(), bench.switch.kept.len());
            assert_eq!(state, (false, Some(index), held));
            assert_eq!(bench.result(), Step::Shown);
            assert_eq!(bench.state.active_index(), index);
        }
    }
}
