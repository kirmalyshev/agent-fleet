//! The folded state saved beside its log, the hub's (`hub.db` -> `hub.state.json`, #1374) and a
//! host's (`replica.db` -> `replica.state.json`, #3019), so a start folds only the events after
//! it. A cache, never a source: whatever is wrong with the file, the whole log is folded instead.

pub(crate) mod host;

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::event::Event;
use crate::idle_state::Episode;
use crate::presence::{Agents, Presence};
use crate::state::decisions::Book;
use crate::state::{HostUpdate, State};
use crate::store::Store;
use host::Kept;

/// Events read from the log at a time. A start that folded as many saves the state for the next.
const PAGE: usize = 10_000;
/// Pages between two saves of a long fold: a `hub --check` stopped by its time limit leaves its
/// work to the next try.
const SAVE_EVERY: usize = 25;

/// What the saved state holds good for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Key {
    /// The binary that folded it (`this_build`): another one may fold the same log differently.
    build: String,
    /// The last event in it: its place in the log and its id.
    seq: i64,
    id: String,
}

#[derive(Serialize, Deserialize)]
struct Saved<S> {
    key: Key,
    state: S,
    rest: Rest,
    /// In the decision book's file only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    book: Option<Book>,
    /// In a host's file only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kept: Option<Kept>,
}

/// The file beside a log that holds what `restore` folds.
#[derive(Clone, Copy)]
enum File {
    /// `hub.state.json`: the state alone.
    State,
    /// `hub.book.json`: the decision book, and the state it needs to be read on.
    Book,
    /// `replica.state.json`: a host's state, and what its loops read beside it.
    Host,
}

impl File {
    fn extension(self) -> &'static str {
        match self {
            Self::State | Self::Host => "state.json",
            Self::Book => "book.json",
        }
    }

    fn who(self) -> &'static str {
        match self {
            Self::State | Self::Book => "hub",
            Self::Host => "host",
        }
    }

    fn fits(self, f: &Folded) -> bool {
        f.book.is_some() == matches!(self, Self::Book)
            && f.kept.is_some() == matches!(self, Self::Host)
    }
}

struct Folded {
    state: State,
    book: Option<Book>,
    kept: Option<Kept>,
    /// The last event in it.
    last: Option<String>,
}

impl Folded {
    fn new(file: File) -> Self {
        Self {
            state: {
                let mut state = State::default();
                state.stages_off = !crate::writers::STAGES_ON;
                state
            },
            book: matches!(file, File::Book).then(Book::default),
            kept: matches!(file, File::Host).then(Kept::default),
            last: None,
        }
    }

    fn kept_refused(&self) -> Option<&Vec<String>> {
        self.kept.as_ref().map(|k| &k.refused)
    }

    fn apply(&mut self, e: &Event) {
        self.state.apply(e);
        if let Some(book) = &mut self.book {
            book.apply(&self.state, e);
        }
        if let Some(kept) = &mut self.kept {
            kept.apply(e);
        }
    }
}

/// What `State`'s own JSON, kept in a shape older binaries read, does not say.
#[derive(Serialize, Deserialize)]
struct Rest {
    /// The last session of an away agent.
    agents: BTreeMap<String, Presence>,
    /// An episode with no ring.
    idle: BTreeMap<String, Episode>,
    /// Whether a host that runs the commit was `Current` or `Updated`, by request and host.
    updates: BTreeMap<String, BTreeMap<String, HostUpdate>>,
}

impl Rest {
    fn of(s: &State) -> Self {
        let results = |(id, u): (&String, &crate::state::Update)| (id.clone(), u.results.clone());
        Rest {
            agents: s.agents.whole().clone(),
            idle: s.idle.clone(),
            updates: s.updates.iter().map(results).collect(),
        }
    }

    fn put_back(self, s: &mut State) {
        s.agents = Agents::from_whole(self.agents);
        s.idle = self.idle;
        for (id, results) in self.updates {
            if let Some(u) = s.updates.get_mut(&id) {
                u.results = results;
            }
        }
    }
}

/// The state of the whole log in `store`: the saved one and the events after it, or a fold of
/// every event. Says on stderr which it was and why.
pub fn state_of(store: &Store) -> Result<State> {
    Ok(restore(
        store,
        Folded::new(File::State),
        File::State,
        this_build,
        PAGE,
    )?
    .state)
}

/// The decision book of the whole log in `store`, read the same way, with the state at its end
/// and the id of its last event: what the caller reads the book on with.
pub fn book_of(store: &Store) -> Result<(State, Book, Option<String>)> {
    let f = restore(store, Folded::new(File::Book), File::Book, this_build, PAGE)?;
    Ok((f.state, f.book.unwrap_or_default(), f.last))
}

/// What names a build: its commit, compiled in, and the content of its file, hashed.
#[derive(Default)]
struct Build(std::sync::OnceLock<Result<String, String>>);

impl Build {
    /// The file at `exe` is read the first time only, and a failed read stays one: later another
    /// program can be under the same path (an update, `cargo install`, Homebrew), and a state
    /// saved under its name would be trusted by it.
    fn name(&self, exe: impl FnOnce() -> Result<std::path::PathBuf>) -> Result<String> {
        let read = || -> Result<String> {
            let exe = std::fs::read(exe()?)?;
            let mut h = std::collections::hash_map::DefaultHasher::new();
            std::hash::Hash::hash(&exe, &mut h);
            let commit = crate::cmdline::COMMIT.unwrap_or("unknown");
            Ok(format!("{commit} {:016x}", std::hash::Hasher::finish(&h)))
        };
        let name = self.0.get_or_init(|| read().map_err(|e| format!("{e:#}")));
        name.clone().map_err(anyhow::Error::msg)
    }
}

fn this_build() -> Result<String> {
    static RUNS: Build = Build(std::sync::OnceLock::new());
    RUNS.name(crate::cmdline::running_exe)
}

/// Called first of all in a hub and a host, before anything can replace the program's file.
pub(crate) fn note_build() {
    if let Err(e) = this_build() {
        eprintln!("agent-fleet: no state is saved or used: this program's file: {e:#}");
    }
}

/// `empty` is what a fold of the whole log begins with.
fn restore(
    store: &Store,
    empty: Folded,
    kind: File,
    build: impl Fn() -> Result<String>,
    page: usize,
) -> Result<Folded> {
    let file = store.path().map(|p| p.with_extension(kind.extension()));
    let loaded = file.as_ref().map(|f| load(f, store, &build));
    let (who, what) = (kind.who(), kind.extension());
    let mut f = match loaded {
        Some(Ok(f)) if kind.fits(&f) && f.kept_refused() == empty.kept_refused() => {
            let id = f.last.as_deref().unwrap_or_default();
            eprintln!("agent-fleet {who}: {what}: starts from the saved one at {id}");
            f
        }
        Some(Ok(_)) => {
            let why = "the saved state was folded with other refusals, or is of another kind";
            eprintln!("agent-fleet {who}: {what}: folds the whole log: {why}");
            empty
        }
        Some(Err(e)) => {
            eprintln!("agent-fleet {who}: {what}: folds the whole log: {e:#}");
            empty
        }
        None => empty,
    };
    // A saved state has the switch of the build that saved it: it is this one's that counts.
    f.state.stages_off = !crate::writers::STAGES_ON;
    let keep = |f: &Folded, folded: usize| {
        let Some(file) = &file else { return };
        if matches!(kind, File::Host) && host::short_of_disk(file) {
            eprintln!("agent-fleet {who}: {what}: not saved: the disk is short");
            return;
        }
        let saved = seq_of_last(store, f).and_then(|seq| save(file, seq, &build, f));
        match saved {
            Ok(()) => eprintln!("agent-fleet {who}: {what}: folded {folded} events and saved"),
            Err(e) => {
                eprintln!("agent-fleet {who}: {what}: folded {folded} events; not saved: {e:#}")
            }
        }
    };
    let (mut folded, mut saved) = (0, 0);
    loop {
        let events = store.after(f.last.as_deref(), page)?;
        let Some(end) = events.last() else { break };
        if let Some(kept) = &f.kept {
            kept.hold_no_refused(store, &events)?;
        }
        for e in &events {
            f.apply(e);
        }
        if let Some(kept) = &mut f.kept {
            kept.trim();
        }
        folded += events.len();
        f.last = Some(end.id.clone());
        if folded - saved >= SAVE_EVERY * page && (f.state.unknown == 0 || f.kept.is_some()) {
            keep(&f, folded);
            saved = folded;
        }
    }
    // The hub only ever appends events it validated: one it cannot fold now means the binary and
    // the log drifted apart, and a skipped `task.assigned` would let a task be granted twice.
    // A host goes on with what it knows, and says that the hub is newer.
    if f.state.unknown > 0 && f.kept.is_none() {
        bail!(
            "the log holds {} events this hub cannot read; run the build that wrote them",
            f.state.unknown
        );
    }
    if f.last.is_some() && folded - saved >= page {
        keep(&f, folded);
    }
    Ok(f)
}

/// What the file saved, if this build made it from this very log.
fn load(file: &Path, store: &Store, build: impl Fn() -> Result<String>) -> Result<Folded> {
    #[derive(Deserialize)]
    struct Head {
        key: Key,
    }
    let json = match std::fs::read(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!("no saved state"),
        r => r.context("the saved state cannot be read")?,
    };
    let key = serde_json::from_slice::<Head>(&json)
        .context("the saved state cannot be read")?
        .key;
    ensure!(key.build == build()?, "another build saved the state");
    ensure!(
        store.seq_of(&key.id)? == Some(key.seq),
        "the saved state is of another log"
    );
    let (state, book, kept) = parse(&json)?;
    Ok(Folded {
        state,
        book,
        kept,
        last: Some(key.id),
    })
}

fn parse(json: &[u8]) -> Result<(State, Option<Book>, Option<Kept>)> {
    let saved: Saved<State> =
        serde_json::from_slice(json).context("the saved state cannot be read")?;
    let mut state = saved.state;
    state.read_starts();
    saved.rest.put_back(&mut state);
    Ok((state, saved.book, saved.kept))
}

/// The place in the log of the last event in `f`.
fn seq_of_last(store: &Store, f: &Folded) -> Result<i64> {
    let id = f.last.as_deref().context("an empty log")?;
    store
        .seq_of(id)?
        .context("the last event is not in the log")
}

/// Removes what a save that was killed left beside `file`. A part has its writer's pid in its
/// name; one of a process that runs stays.
fn sweep_parts(file: &Path) {
    let (Some(dir), Some(name)) = (file.parent(), file.file_name()) else {
        return;
    };
    let ours = format!(".{}.", name.to_string_lossy());
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name();
        let pid = name
            .to_str()
            .and_then(|n| {
                n.strip_prefix(&ours)?
                    .strip_suffix(".part")?
                    .split('.')
                    .next()
            })
            .and_then(|pid| pid.parse().ok());
        if pid.is_some_and(|pid| !crate::scan::alive(pid)) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Replaces `file` in one step, and only with a file that reads back as `f`, whose last event is
/// at `seq` in the log.
fn save(file: &Path, seq: i64, build: impl Fn() -> Result<String>, f: &Folded) -> Result<()> {
    let id = f.last.clone().context("an empty log")?;
    let state = &f.state;
    let saved = Saved {
        key: Key {
            build: build()?,
            seq,
            id,
        },
        state,
        rest: Rest::of(state),
        book: f.book.clone(),
        kept: f.kept.clone(),
    };
    let dir = file.parent().context("no directory")?;
    sweep_parts(file);
    let name = file.file_name().context("no file name")?.to_string_lossy();
    // Of this user alone, as the log is: it holds texts of tells.
    let mut tmp = tempfile::Builder::new()
        .prefix(&format!(".{name}.{}.", std::process::id()))
        .suffix(".part")
        .tempfile_in(dir)?;
    tmp.write_all(&serde_json::to_vec(&saved)?)?;
    tmp.as_file().sync_all()?;
    let (back, book, kept) = parse(&std::fs::read(tmp.path())?)?;
    ensure!(book == f.book, "the book reads back as another");
    ensure!(kept == f.kept, "the kept events read back as others");
    ensure!(
        back == *state,
        "it reads back with another {}",
        differing(&back, state).join(", ")
    );
    tmp.persist(file)?;
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}

/// The fields of `State` that differ, by name only.
fn differing(a: &State, b: &State) -> Vec<String> {
    // Pretty debug output puts each field on a line of its own, indented by four.
    let fields = |s: &State| {
        let mut out: BTreeMap<String, String> = BTreeMap::new();
        let mut name = String::new();
        for line in format!("{s:#?}").lines() {
            if let Some(f) = line.strip_prefix("    ")
                && f.starts_with(|c: char| c.is_ascii_lowercase())
            {
                name = f.split(':').next().unwrap_or(f).to_string();
            }
            *out.entry(name.clone()).or_default() += line;
        }
        out.remove("mail_due"); // no part of the state
        out
    };
    let (a, b) = (fields(a), fields(b));
    let differs =
        |(name, text): (&String, &String)| (b.get(name) != Some(text)).then(|| name.clone());
    a.iter().filter_map(differs).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn ev(n: u64, ty: &str, data: Value) -> Event {
        let at = chrono::Utc::now() - chrono::Duration::minutes(60);
        let ts = at + chrono::Duration::seconds(n as i64);
        serde_json::from_value(json!({
            "id": ulid::Ulid::from_parts(ts.timestamp_millis() as u64, 1).to_string(),
            "v": 1, "ts": ts, "actor": { "kind": "host", "id": "host:h" }, "project": "p",
            "type": ty, "data": data,
        }))
        .unwrap()
    }

    fn up(n: u64, agent: &str) -> Event {
        let data = json!({ "agent": agent, "host": "h", "state": "idle", "pane": "w1:p1" });
        ev(n, "agent.up", data)
    }

    fn build(name: &'static str) -> impl Fn() -> Result<String> {
        move || Ok(name.to_string())
    }

    const GONE: &str = "agent:h/s/gone";

    /// A log whose last event is the down of `GONE`, and an older `agent.up` of it, still to come.
    fn log(dir: &Path) -> (Store, Event) {
        let store = Store::open(&dir.join("hub.db")).unwrap();
        let late = up(1, GONE);
        store.append(&up(2, "agent:h/s/a")).unwrap();
        store.append(&up(3, GONE)).unwrap();
        let load = json!({ "load1": 0.1, "load5": 7.300000000000001, "load15": 1e-7,
            "cores": 8, "memory_used": 3, "memory_total": 9 });
        let health = json!({ "host": "h", "disk_free": 1, "disk_total": 2, "agents": 2,
            "machine": load });
        store.append(&ev(4, "host.health", health)).unwrap();
        store
            .append(&ev(5, "agent.down", json!({ "agent": GONE })))
            .unwrap();
        (store, late)
    }

    fn whole(store: &Store) -> State {
        let mut state = State::fold(&store.all().unwrap());
        state.stages_off = !crate::writers::STAGES_ON;
        state
    }

    fn saved_file(dir: &Path) -> std::path::PathBuf {
        dir.join("hub.state.json")
    }

    #[test]
    fn a_saved_state_and_the_rest_of_the_log_fold_as_the_whole_log() {
        let dir = tempfile::tempdir().unwrap();
        let (store, late) = log(dir.path());
        restore(&store, Folded::new(File::State), File::State, build("b"), 1).unwrap();
        let saved = load(&saved_file(dir.path()), &store, build("b"))
            .unwrap()
            .state;
        assert_eq!(saved, whole(&store));
        // Refused only by a state that still knows which session of the agent ended.
        store.append(&late).unwrap();
        store.append(&up(6, "agent:h/s/b")).unwrap();
        let s = restore(
            &store,
            Folded::new(File::State),
            File::State,
            build("b"),
            100,
        )
        .unwrap()
        .state;
        assert!(!s.agents.contains_key(GONE) && s.agents.contains_key("agent:h/s/b"));
        assert_eq!(s, whole(&store));
    }

    #[test]
    fn the_file_keeps_what_the_states_own_json_leaves_out() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = log(dir.path());
        let hog = json!({ "host": "h", "pgid": 7, "procs": 1, "pids": [7], "cpu_pct": 300,
            "chain": [], "foreign": true });
        store.append(&ev(7, "proc.hog", hog)).unwrap();
        let ask = ev(8, "update.requested", json!({}));
        store.append(&ask).unwrap();
        let mut state = whole(&store);
        state.idle.insert("agent:h/s/a".into(), Episode::default());
        let current = HostUpdate::Current { commit: None };
        let update = state.updates.get_mut(&ask.id).unwrap();
        update.results.insert("h".into(), current);
        assert!(state.hogs.values().any(|h| h.group.foreign));

        let file = saved_file(dir.path());
        let folded = Folded {
            state: state.clone(),
            book: None,
            kept: None,
            last: Some(ask.id.clone()),
        };
        save(
            &file,
            seq_of_last(&store, &folded).unwrap(),
            build("b"),
            &folded,
        )
        .unwrap();
        assert_eq!(load(&file, &store, build("b")).unwrap().state, state);

        let mut other = state.clone();
        other.idle.clear();
        other.updates.clear();
        assert_eq!(differing(&other, &state), ["idle", "updates"]);
    }

    #[test]
    fn a_fold_that_stops_midway_leaves_its_work_to_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("hub.db")).unwrap();
        let events: Vec<Event> = (0..SAVE_EVERY as u64 + 2)
            .map(|n| up(n, &format!("agent:h/s/a{n}")))
            .collect();
        for e in &events {
            store.append(e).unwrap();
        }
        store.append(&ev(99, "no.such", json!({}))).unwrap();
        assert!(restore(&store, Folded::new(File::State), File::State, build("b"), 1).is_err());
        let f = load(&saved_file(dir.path()), &store, build("b")).unwrap();
        let (saved, id) = (f.state, f.last.unwrap());
        assert_eq!(id, events[SAVE_EVERY - 1].id);
        let mut folded = State::fold(&events[..SAVE_EVERY]);
        folded.stages_off = !crate::writers::STAGES_ON;
        assert_eq!(saved, folded);
    }

    #[test]
    fn a_file_of_another_build_or_log_or_a_broken_one_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = log(dir.path());
        restore(&store, Folded::new(File::State), File::State, build("b"), 1).unwrap();
        let file = saved_file(dir.path());
        let why = |store: &Store, b| load(&file, store, build(b)).err().unwrap().to_string();
        assert!(why(&store, "c").contains("another build"));

        // The same last event at another place in the log.
        let other = tempfile::tempdir().unwrap();
        let moved = Store::open(&other.path().join("hub.db")).unwrap();
        moved.append(store.all().unwrap().last().unwrap()).unwrap();
        assert!(why(&moved, "b").contains("another log"));
        // Another event at the same place.
        let other = tempfile::tempdir().unwrap();
        let replaced = Store::open(&other.path().join("hub.db")).unwrap();
        for n in 11..15 {
            replaced.append(&up(n, "agent:h/s/x")).unwrap();
        }
        assert!(why(&replaced, "b").contains("another log"));

        let json = std::fs::read(&file).unwrap();
        for bad in [&b""[..], b"{}", &json[..json.len() / 2]] {
            std::fs::write(&file, bad).unwrap();
            assert!(why(&store, "b").contains("cannot be read"));
            assert_eq!(
                restore(&store, Folded::new(File::State), File::State, build("b"), 1)
                    .unwrap()
                    .state,
                whole(&store)
            );
            load(&file, &store, build("b")).unwrap();
        }
    }

    /// #2923: a state with an agent past a prompt is saved and read. The same file in the shape
    /// the build without the mend wrote, `since` twice, is thrown away and the log folded anew.
    #[test]
    fn a_saved_file_with_two_since_keys_is_folded_anew() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = log(dir.path());
        let a = "agent:h/s/a";
        let tell = json!({ "to": a, "kind": "TASK", "ref": "x", "text": "t" });
        store.append(&ev(6, "msg.sent", tell)).unwrap();
        for (n, state) in [(7, "blocked"), (8, "working")] {
            let data = json!({ "agent": a, "state": state });
            store.append(&ev(n, "agent.state", data)).unwrap();
        }
        for kind in [File::State, File::Book] {
            restore(&store, Folded::new(kind), kind, build("b"), 1).unwrap();
            let file = dir.path().join(format!("hub.{}", kind.extension()));
            let saved = load(&file, &store, build("b")).unwrap().state;
            assert_eq!(saved, whole(&store));
            let text = std::fs::read_to_string(&file).unwrap();
            let old = text.replace("\"working_since\":", "\"since\":");
            assert_ne!(old, text, "an agent is past a prompt");
            std::fs::write(&file, old).unwrap();
            let why = load(&file, &store, build("b")).err().unwrap();
            assert!(format!("{why:#}").contains("duplicate field"), "{why:#}");
            let folded = restore(&store, Folded::new(kind), kind, build("b"), 1)
                .unwrap()
                .state;
            assert_eq!(folded, whole(&store));
        }
    }

    #[test]
    fn a_state_that_cannot_be_saved_still_starts_the_hub() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = log(dir.path());
        std::fs::create_dir(saved_file(dir.path())).unwrap();
        assert_eq!(
            restore(&store, Folded::new(File::State), File::State, build("b"), 1)
                .unwrap()
                .state,
            whole(&store)
        );
        // Nothing is left beside the log but the log and what was there.
        let left = std::fs::read_dir(dir.path()).unwrap().flatten();
        assert!(
            left.map(|e| e.file_name())
                .all(|n| n.to_string_lossy().starts_with("hub."))
        );
    }

    #[test]
    fn a_short_start_saves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = log(dir.path());
        restore(&store, Folded::new(File::State), File::State, build("b"), 5).unwrap();
        assert!(!saved_file(dir.path()).exists());
    }

    #[test]
    fn a_file_replaced_under_a_running_program_does_not_change_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("agent-fleet");
        let at = || Ok(exe.clone());
        let missing = Build::default();
        assert!(missing.name(at).is_err());
        std::fs::write(&exe, "old").unwrap();
        let runs = Build::default();
        let old = runs.name(at).unwrap();
        std::fs::write(&exe, "new").unwrap();
        assert_eq!(runs.name(at).unwrap(), old);
        assert_ne!(Build::default().name(at).unwrap(), old, "the same commit");
        assert!(missing.name(at).is_err(), "never the later file's");
    }

    #[test]
    fn this_build_names_the_binary_it_runs_from() {
        assert_eq!(this_build().unwrap(), this_build().unwrap());
    }

    #[test]
    fn the_book_file_is_read_on_and_is_the_book_of_the_whole_log() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = log(dir.path());
        let noted = ev(
            90,
            "decision.noted",
            json!({"words": "yes", "said": "chat"}),
        );
        store.append(&noted).unwrap();
        restore(&store, Folded::new(File::Book), File::Book, build("b"), 1).unwrap();
        let later = ev(91, "decision.noted", json!({"words": "no", "said": "chat"}));
        store.append(&later).unwrap();
        let read_on =
            restore(&store, Folded::new(File::Book), File::Book, build("b"), 100).unwrap();
        let all = store.after(None, 1000).unwrap();
        assert_eq!(read_on.book, Some(Book::fold(&all).1));
        assert_eq!(read_on.last, Some(later.id));
        assert!(dir.path().join("hub.book.json").exists());
    }
}
