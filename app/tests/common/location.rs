use pixeltorrent::commands::{self, CmdError, LocationMode, LocationOutcome};
use pixeltorrent::engine::{Backend, Engine};
use pixeltorrent::store::Store;
use std::sync::Mutex;

/// `commands::set_location` for the torrent that has the id now.
pub fn set_location<B: Backend>(
    engine: &Mutex<Engine<B>>,
    store: &Store,
    id: &str,
    dir: &str,
    mode: LocationMode,
) -> Result<LocationOutcome, CmdError> {
    let generation = engine.lock().unwrap().generation(id).unwrap_or_default();
    commands::set_location(engine, store, id, generation, dir, mode)
}
