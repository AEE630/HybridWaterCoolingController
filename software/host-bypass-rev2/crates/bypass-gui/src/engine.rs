//! Engine boundary and managed application state.
//!
//! `LinkSource` deliberately exposes no method that writes a byte. M2-1b adds exactly
//! one more non-mutating accessor, [`LinkSource::serial_io`], which hands out the serial
//! engine's I/O handle so `AppState::service_io` and the command gate can do driver work
//! **outside** this lock; `tick` itself only projects an already-published snapshot. The
//! mutating half of the frozen surface (`connect` / `disconnect` / `apply` / `dissect` /
//! `replay` / `inject_bad_ctrl`) lives on that handle (`SerialIo`), reached only through
//! `control.rs`; M2-3 added the last three there, with `wire_ops.rs` owning their policy.
//! [`LinkSource::latch_observed`], added in M2-1a, remains a pure non-blocking read.
//!
//! ## Lock boundary (67 §4.1/§4.2 — a safety fact, not a performance note)
//!
//! `Hub::engine` may only ever be held for the engine's own work: [`AppState::sample`]
//! takes it, asks the engine for one snapshot, stamps the four shell-owned keys and
//! releases it **before returning**. Publishing ([`AppState::publish`]) takes the
//! snapshot store's own lock and nothing else, and the JSON pass that feeds the event
//! channel runs on the snapshot [`SnapshotStore::latest`] hands out — after both of
//! those locks are gone.
//!
//! Anything longer — a disk write, a formatted log line, a `serde_json` pass — inside
//! the engine lock would delay the 50 ms tick and with it the 500 ms heartbeat; the
//! board's 2 s lease then takes the outputs away. That is why none of those three
//! things exists inside `sample`, and why the split is pinned by
//! `a_published_snapshot_and_its_json_never_wait_for_the_engine_lock`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::dto::{Engine, TickDto};
use crate::serial_link::SerialIo;
use crate::snapshot::SnapshotStore;

/// Additive snapshot key (67 §4.2). Bump only with a documented migration.
pub const SCHEMA_VERSION: u32 = 1;

/// Wall-clock milliseconds since the Unix epoch. Host time, not a protocol
/// timestamp; the board's frames carry none.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// The engine boundary. Implementations must not write a byte from `tick`; the
/// engines that exist today only project a snapshot.
pub trait LinkSource: Send {
    fn engine(&self) -> Engine;
    fn tick(&mut self) -> TickDto;

    /// The board's overcurrent latch **as this engine has observed it**: `Some(true)` is the board
    /// reporting the latch, `Some(false)` is it positively reporting no latch, `None` is the
    /// question never having been answered.
    ///
    /// A pure, non-blocking snapshot read on the one axis the heartbeat ladder is already fed —
    /// the serial engine reads its newest telemetry frame, the debug control fixture reads its
    /// simulated board's newest published frame — so it moves no byte, spends no seq and takes no
    /// second lock. It exists for the latch-rejection notice alone, which is an M2-1c2
    /// command-path decoration; the Apply path writes precisely what it wrote before this method
    /// did.
    ///
    /// The default answers `None` ("not observed"), so an engine that has not bound it stays silent
    /// rather than asserting a latch it cannot see. `None` is never `Some(false)`: a latch nobody
    /// observed is not a fact about this board.
    #[allow(dead_code)] // the apply path reads `SerialIo::latch_observed`; this is the engine-object form
    fn latch_observed(&self) -> Option<bool> {
        None
    }

    /// Register the operator's control-authority belief. An engine that binds no belief host
    /// **refuses**: answering `Ok` would let the arm switch look accepted while the next tick
    /// still projected the default — the silent-drop middle state this crate refuses to have.
    /// `SerialLink` overrides this onto the same `SerialIo` session fields the command gate uses,
    /// and the debug control fixture overrides it onto its own simulated session, so no entry
    /// point can hold two beliefs; an engine that binds neither answers this refusal.
    #[allow(dead_code)] // the Tauri command reaches the belief through `SerialIo`/`FixtureIo`; this is the contract default
    fn set_authority(&mut self, armed: bool, released: bool) -> Result<(), String> {
        let _ = (armed, released);
        Err("当前引擎没有绑定控制权信念宿主：这条动作没有被任何引擎字段接收，因此本机拒绝登记它，\
             而不是收下确认后丢掉。"
            .to_string())
    }

    /// Register the operator's feed parameters. Same refusal rule as [`LinkSource::set_authority`]:
    /// an engine with no feed host must not accept a switch and a denominator it cannot hold.
    #[allow(dead_code)] // the Tauri command reaches the store through `SerialIo`; this is the contract default
    fn set_feedforward(&mut self, active: bool, max_power_w: Option<f32>) -> Result<(), String> {
        let _ = (active, max_power_w);
        Err("当前引擎没有绑定前馈参数宿主：这个开关与这个分母没有被任何引擎字段接收，\
             因此本机拒绝登记它，而不是收下确认后丢掉。"
            .to_string())
    }

    /// The component this tick's ladder offers a duty byte, and `None` when it offers none.
    ///
    /// A pure read of the ladder the engine stepped during `tick`; it moves no byte and spends no
    /// seq. `None` covers the switch being off, an absent/aged input and a missing branch — an
    /// engine that bound no feed host answers `None` rather than inventing a component. S3's
    /// apply path reaches the same answer through `ControlIo::feed_mix`; this is the contract
    /// default that keeps an unbound engine silent.
    #[allow(dead_code)] // the apply path reads its own handle; this is the trait-default form
    fn feed_mix(&self) -> Option<crate::command::FeedMix> {
        None
    }

    /// The engine's I/O handle, when it has one. `AppState` caches it at construction so the
    /// tick task and M2-1c's commands can service the port **outside** `AppState::engine`;
    /// `tick` itself never touches a driver.
    fn serial_io(&self) -> Option<Arc<SerialIo>> {
        None
    }

    /// The debug fixture's control handle, when this engine is the fixture. Debug-only by
    /// construction: the method and the field it fills do not exist in a release build, and the
    /// fixture module is not declared there at all (D3). `SerialLink` inherits `None`, so the
    /// command gate keeps preferring a real port whenever one exists.
    #[cfg(debug_assertions)]
    fn fixture_io(&self) -> Option<Arc<crate::fixture::FixtureIo>> {
        None
    }
}

/// Managed Tauri state: one engine behind one mutex, plus the read-only snapshot
/// store and the engine identity cached before the engine moved into the mutex.
pub struct AppState {
    pub engine: Mutex<Box<dyn LinkSource>>,
    pub store: SnapshotStore,
    /// The serial engine's I/O side, cached before the engine moved into the mutex. `None`
    /// for the fixture: it has no port and no producer.
    pub serial_io: Option<Arc<SerialIo>>,
    /// The debug fixture's control handle, cached beside `serial_io`. Debug-only: a release
    /// build has no field, no fixture module and therefore no path from a command to a mock.
    #[cfg(debug_assertions)]
    pub fixture_io: Option<Arc<crate::fixture::FixtureIo>>,
    pub engine_name: &'static str,
    pub engine_is_mock: bool,
    pub emit_errors: AtomicU64,
    /// The session identity stamped on every tick. Re-stamped by the command gate on a successful
    /// `connect` and on every `disconnect` (M1-CONTRACT §2), which is why it is atomic and not a
    /// plain field: the tick task reads it without the engine lock.
    session_id: AtomicU64,
    /// Test-only count of [`AppState::begin_session`] calls. The id itself is wall-clock based
    /// (`now_ms().max(previous + 1)`), so a boundary count is the only exact way to assert "one
    /// boundary" without depending on how many milliseconds the scheduler spent.
    #[cfg(test)]
    session_boundaries: AtomicU64,
}

impl AppState {
    pub fn new(engine: Box<dyn LinkSource>) -> Self {
        let reported = engine.engine();
        let serial_io = engine.serial_io();
        #[cfg(debug_assertions)]
        let fixture_io = engine.fixture_io();
        Self {
            engine: Mutex::new(engine),
            store: SnapshotStore::new(crate::snapshot::SNAPSHOT_RING_CAPACITY),
            serial_io,
            #[cfg(debug_assertions)]
            fixture_io,
            engine_name: reported.as_str(),
            engine_is_mock: reported.is_mock(),
            emit_errors: AtomicU64::new(0),
            session_id: AtomicU64::new(now_ms()),
            #[cfg(test)]
            session_boundaries: AtomicU64::new(0),
        }
    }

    /// Begin a new session: called by the command gate after a successful `connect` and on every
    /// `disconnect`. Strictly increasing, so two boundaries inside one millisecond still produce
    /// two different ids (the gate serializes the two callers, so no CAS loop is needed).
    pub fn begin_session(&self) -> u64 {
        let previous = self.session_id.load(Ordering::Relaxed);
        let id = now_ms().max(previous.saturating_add(1));
        self.session_id.store(id, Ordering::Relaxed);
        #[cfg(test)]
        self.session_boundaries.fetch_add(1, Ordering::Relaxed);
        id
    }

    /// Test-only: how many session boundaries this state has taken. See the field note.
    #[cfg(test)]
    pub fn session_boundaries(&self) -> u64 {
        self.session_boundaries.load(Ordering::Relaxed)
    }

    /// The current session id, as the tick stamps it.
    pub fn session_id(&self) -> u64 {
        self.session_id.load(Ordering::Relaxed)
    }

    /// One I/O service step, called by the tick task **before** [`AppState::sample`] and
    /// therefore outside the engine lock. Exactly one of the two handles is ever present: the
    /// serial engine's port, or (debug builds only) the fixture's simulated session.
    pub fn service_io(&self) {
        if let Some(io) = self.serial_io.as_ref() {
            io.service();
        }
        #[cfg(debug_assertions)]
        if let Some(io) = self.fixture_io.as_ref() {
            io.service();
        }
    }

    /// Fill the four shell-owned keys. The engine owns everything else.
    pub fn next_tick(&self, engine: &mut dyn LinkSource) -> TickDto {
        let mut dto = engine.tick();
        dto.schema_version = SCHEMA_VERSION;
        dto.seq = self.store.next_seq();
        dto.produced_at_ms = now_ms();
        dto.session_id = self.session_id();
        dto
    }

    /// One tick's engine work, and the **whole** of the engine lock's scope.
    ///
    /// The lock is released before this returns, so a caller can publish the snapshot, serialize it
    /// and emit it without ever stretching the engine's critical section — the boundary 67 §4.1
    /// makes a safety rule: whatever holds `Hub::engine` delays the heartbeat, and 2 s of delay
    /// hands the board's outputs to firmware.
    pub fn sample(&self) -> Arc<TickDto> {
        let mut engine = crate::snapshot::lock_now(&self.engine);
        let dto = self.next_tick(engine.as_mut());
        // Explicit, and load-bearing: nothing below this line may run with the engine lock held.
        drop(engine);
        Arc::new(dto)
    }

    /// Hand one snapshot to the store. Takes the store's own lock only, never the engine's.
    pub fn publish(&self, snapshot: Arc<TickDto>) {
        self.store.publish(snapshot);
    }
}

/// Engine selection (67 §0.2 / D3), split into a pure decision so its release arm can be tested.
/// `true` = [`crate::serial_link::SerialLink`], which starts closed and opens a port only on an
/// explicit user action (D5).
///
/// * debug: `BYPASS_GUI_ENGINE=serial` selects the serial engine; everything else (unset,
///   empty, a typo, `mock`) selects the fixture;
/// * release: the serial engine, always. `BYPASS_GUI_ENGINE` is **ignored** and the mock is
///   not compiled, so no value of the variable — including `mock` — can put synthetic numbers in a
///   release window.
///
/// The signature takes the build profile as a parameter because `cargo test` only ever runs the
/// debug profile: an inline `cfg!` could never be driven to its release arm.
///
/// Divergence from the debug station, on purpose: `link.rs::engine_select` let `mock` win in a
/// release build. D3 forbids a release mock entry point, so that row of the ported table reads the
/// other way here and the case name pins it.
pub fn engine_select(env_value: Option<&str>, debug_build: bool) -> bool {
    if !debug_build {
        return true;
    }
    env_value == Some("serial")
}

/// Pick the engine the window runs, and start its source pump.
///
/// The pump is the **client** of `\\.\pipe\hwcc-bypass-src-1` (or `BYPASS_PIPE_NAME`): it starts a
/// fetch thread and never the sidecar process (D1), it reads no exit code (D10), and it keeps every
/// sidecar reading in memory for the `source` slot. The serial engine gets the real probe; the debug
/// fixture gets a synthetic NDJSON probe so the frontend can render the strip without a sidecar.
pub fn build_engine() -> Box<dyn LinkSource> {
    let requested = std::env::var("BYPASS_GUI_ENGINE").ok();
    let serial = engine_select(requested.as_deref(), cfg!(debug_assertions));
    let source_state = crate::source_state::SourceState::new();
    #[cfg(debug_assertions)]
    {
        if serial {
            crate::source_state::start_pipe_pump(Arc::clone(&source_state));
        } else {
            crate::fixture::start_synthetic_source(Arc::clone(&source_state));
        }
    }
    #[cfg(not(debug_assertions))]
    {
        // D3: the variable is ignored in a release build, and `fixture` is not compiled.
        let _ = serial;
        crate::source_state::start_pipe_pump(Arc::clone(&source_state));
    }
    build_engine_with_source_and_feed(
        source_state,
        serial,
        // D5: the denominator survives a restart; the switch is never persisted (see `feed.rs`).
        crate::feed::PersistedFeed::load(),
    )
}

/// [`build_engine_with_source_and_feed`] without a D5 seed, for tests that bind both engines to
/// one holder without starting a pump, a pipe or a thread. Test-only: the shell always reads the
/// operator's stored denominator, and a test-built engine must stay memory-only.
#[cfg(test)]
pub(crate) fn build_engine_with_source(
    source_state: Arc<crate::source_state::SourceState>,
    serial: bool,
) -> Box<dyn LinkSource> {
    build_engine_with_source_and_feed(
        source_state,
        serial,
        crate::feed::PersistedFeed::default(),
    )
}

/// [`build_engine_with_source`] plus the D5 seed. Tests call the two-argument form, which stays
/// memory-only; only the shell's `build_engine` reads the operator's stored denominator.
pub(crate) fn build_engine_with_source_and_feed(
    source_state: Arc<crate::source_state::SourceState>,
    serial: bool,
    persisted: crate::feed::PersistedFeed,
) -> Box<dyn LinkSource> {
    #[cfg(debug_assertions)]
    if !serial {
        return Box::new(crate::fixture::FixtureEngine::with_source_state_and_feed(
            source_state,
            persisted,
        ));
    }
    #[cfg(not(debug_assertions))]
    let _ = serial;
    Box::new(crate::serial_link::SerialLink::with_source_state_and_feed(
        source_state,
        persisted,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source_state::{FetchOutcome, SourceClaim, SourceState};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    #[test]
    fn idle_snapshot_claims_no_data_and_no_connection() {
        let mut engine = crate::serial_link::SerialLink::new();
        let dto = engine.tick();
        assert_eq!(dto.engine, Engine::Serial);
        assert!(!dto.link.open);
        assert!(!dto.link.alive);
        assert!(dto.telemetry.is_none());
        assert!(dto.command.is_none());
    }

    #[test]
    fn next_tick_stamps_seq_clock_schema_and_session() {
        let mut engine = crate::serial_link::SerialLink::new();
        let state = AppState::new(Box::new(crate::serial_link::SerialLink::new()));
        let first = state.next_tick(&mut engine);
        let second = state.next_tick(&mut engine);
        assert_eq!(first.schema_version, SCHEMA_VERSION);
        assert_eq!(first.seq, 1);
        assert_eq!(second.seq, 2);
        assert!(first.produced_at_ms > 0);
        assert_eq!(first.session_id, second.session_id);
    }

    /// `(BYPASS_GUI_ENGINE, debug_build) -> serial?`: the shapes the selector must keep apart — the
    /// two explicit names in a debug build, the debug profile default, and the release build's one
    /// answer. Unrecognised forms (a typo, an empty variable) must never resolve to mock.
    ///
    /// Two rows are rev2's, not the debug station's: a release build answers `serial` for `mock`
    /// and for a typo, because D3 compiles no mock and a bench typo has to reach the real port
    /// rather than fill the window with synthetic numbers an operator would read as live.
    fn cases() -> Vec<(Option<&'static str>, bool, bool)> {
        vec![
            (Some("serial"), true, true),
            (Some("mock"), true, false),
            (None, true, false),
            (None, false, true),
            (Some("SERIAL"), false, true),
            (Some("garbage"), true, false),
            (Some("mock"), false, true),
            (Some("garbage"), false, true),
            (Some(""), false, true),
        ]
    }

    #[test]
    fn engine_select_names_an_engine_or_falls_back_to_the_profile_default() {
        for (env_value, debug_build, want_serial) in cases() {
            let got = engine_select(env_value, debug_build);
            assert_eq!(
                got, want_serial,
                "engine_select({env_value:?}, debug_build={debug_build}) returned {got}, want \
                 {want_serial}"
            );
        }
    }

    /// An engine that binds none of the trait defaults: only the two required methods.
    struct BareEngine;

    impl LinkSource for BareEngine {
        fn engine(&self) -> Engine {
            Engine::Serial
        }

        fn tick(&mut self) -> TickDto {
            TickDto::idle(Engine::Serial)
        }
    }

    /// The one trait default M2-1a adds is an observation, not an action: an engine that never
    /// binds [`LinkSource::latch_observed`] answers "not observed", never a claim of a clear latch.
    #[test]
    fn the_default_latch_observation_is_not_observed_rather_than_clear() {
        assert_eq!(BareEngine.latch_observed(), None);
        assert_ne!(BareEngine.latch_observed(), Some(false));
        assert!(BareEngine.serial_io().is_none());
        // And the one consumer: an unread latch must not be asserted in an ack.
        let cmd = crate::dto::CommandDto {
            pump_a: 1,
            pump_b: 1,
            fan: 1,
            switches: 0x01,
            seq: 7,
            self_test: false,
        };
        assert_eq!(
            crate::control::latch_rejection_notice(BareEngine.latch_observed(), &cmd),
            None
        );
    }

    /// The two settings' trait defaults: an engine that never bound a belief host refuses in
    /// words. `Ok` here would be the silent-drop middle state — the operator's switch looks
    /// accepted while the next tick still projects the default pair.
    #[test]
    fn an_engine_that_never_bound_the_belief_surface_refuses_instead_of_nodding() {
        let mut engine = BareEngine;
        for refusal in [
            engine.set_authority(true, false).unwrap_err(),
            engine.set_feedforward(true, Some(700.0)).unwrap_err(),
            engine.set_feedforward(false, None).unwrap_err(),
        ] {
            assert!(!refusal.is_empty(), "an unbound setting was refused without a reason");
        }
        // The belief the projection reads is untouched: no setter wrote anything to nod at.
        assert_eq!(
            crate::authority::authority_dto(false, false, None, None, None, None).effect_verdict,
            crate::authority::EffectVerdict::Unknown
        );
    }

    /// Legacy `app.rs::an_engine_that_never_bound_the_feed_surface_offers_no_component` —
    /// restored. The `feed_mix` trait default answers `None`, so synthesis returns the operator's
    /// frame verbatim (`40/40/40`) and reports no component: an engine with no feed host cannot
    /// invent one.
    #[test]
    fn an_engine_that_never_bound_the_feed_surface_offers_no_component() {
        let request = crate::dto::CommandDto {
            pump_a: 40,
            pump_b: 40,
            fan: 40,
            switches: 0x07,
            seq: 4,
            self_test: false,
        };
        assert_eq!(BareEngine.feed_mix(), None);
        let sent = crate::command::synthesize(&request, BareEngine.feed_mix());
        assert_eq!(sent, request, "an unbound engine moved a duty byte");
        assert_eq!(BareEngine.feed_mix(), None, "the default invented a component on the second ask");
        assert_eq!(
            crate::command::to_packet(&sent).expect("legal").encode(),
            crate::command::to_packet(&request).expect("legal").encode()
        );
    }

    /// The shell's D5 seed reaches both engine shapes: the stored denominator is projected with
    /// the switch **off** (it is never persisted) once a fresh input exists, and an input-less
    /// tick projects P0-A's inert object instead of the seed beside six nulls.
    #[test]
    fn the_shell_seeds_both_engines_from_the_stored_denominator_and_never_the_switch() {
        use crate::dto::FeedforwardDto;

        let persisted = crate::feed::PersistedFeed {
            storage: None,
            denominator: Some(640.0),
        };
        let state = SourceState::new();
        let mut serial = build_engine_with_source_and_feed(
            Arc::clone(&state),
            true,
            persisted.clone(),
        );
        assert_eq!(
            serial.tick().feedforward,
            FeedforwardDto::default(),
            "an input-less tick projected the seeded denominator as a computed feedforward"
        );
        assert!(state.publish(&FetchOutcome::claim(SourceClaim::Live { total_power_w: Some(0.0) })));
        state.pin_reported_age_for_tests(0);
        let payload = serial.tick();
        assert!(!payload.feedforward.active, "the persisted seed turned the switch on");
        assert_eq!(payload.feedforward.max_power_w, Some(640.0));
        assert_eq!(payload.feedforward.total_power_w, Some(0.0));

        #[cfg(debug_assertions)]
        {
            let state = SourceState::new();
            let mut fixture = build_engine_with_source_and_feed(
                Arc::clone(&state),
                false,
                persisted,
            );
            assert_eq!(fixture.tick().feedforward, FeedforwardDto::default());
            assert!(state.publish(&FetchOutcome::claim(SourceClaim::Live { total_power_w: Some(0.0) })));
            state.pin_reported_age_for_tests(0);
            let payload = fixture.tick();
            assert!(!payload.feedforward.active);
            assert_eq!(payload.feedforward.max_power_w, Some(640.0));
            assert_eq!(
                payload.feedforward.ff_pump,
                Some(0.0),
                "a measured 0 W is computed, and the switch keeps it off the wire"
            );
            assert!(fixture.feed_mix().is_none(), "the persisted seed turned the switch on");
        }
    }

    /// An engine whose `tick` parks until the test releases it, so the critical section can be
    /// observed from another thread.
    struct GateEngine {
        entered: Arc<AtomicBool>,
        release: Arc<AtomicBool>,
    }

    impl LinkSource for GateEngine {
        fn engine(&self) -> Engine {
            Engine::Serial
        }

        fn tick(&mut self) -> TickDto {
            self.entered.store(true, Ordering::SeqCst);
            let deadline = Instant::now() + Duration::from_secs(2);
            while !self.release.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            TickDto::idle(Engine::Serial)
        }
    }

    /// The lock boundary, pinned as behaviour: while one tick is inside the engine lock, the store
    /// still publishes, pages its ring and serializes JSON without waiting on it. Anything that
    /// moved serialization (or a disk write) into the engine lock would turn this into a timeout.
    #[test]
    fn a_published_snapshot_and_its_json_never_wait_for_the_engine_lock() {
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let state = Arc::new(AppState::new(Box::new(GateEngine {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
        })));
        let sampling = {
            let state = Arc::clone(&state);
            std::thread::spawn(move || state.sample())
        };
        let waited = Instant::now();
        while !entered.load(Ordering::SeqCst) && waited.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            entered.load(Ordering::SeqCst),
            "the gate engine never reached its tick"
        );
        // The engine lock really is held by the sampling thread right now.
        assert!(
            state.engine.try_lock().is_err(),
            "sample() did not hold the engine lock while the engine worked"
        );

        // Publishing, paging and serializing all complete against that held lock.
        let began = Instant::now();
        state.publish(Arc::new(TickDto::idle(Engine::Serial)));
        let stored = state
            .store
            .latest()
            .expect("a published snapshot is readable");
        let json = serde_json::to_string(stored.as_ref()).expect("the payload serializes");
        let page = state.store.wire_page(None);
        assert_eq!(page.returned, 0);
        let value: serde_json::Value = serde_json::from_str(&json).expect("the payload is JSON");
        assert_eq!(
            value.as_object().expect("an object").len(),
            16,
            "the serialized snapshot must keep the frozen sixteen keys (source, authority and feedforward appended)"
        );
        assert!(
            began.elapsed() < Duration::from_millis(150),
            "publish/JSON/page waited {:?} on the engine lock",
            began.elapsed()
        );

        release.store(true, Ordering::SeqCst);
        let produced = sampling.join().expect("the sampling thread must not panic");
        assert_eq!(produced.seq, 1, "the sample was not stamped by the shell");
        assert!(
            state.engine.try_lock().is_ok(),
            "the engine lock must be free once sample() returned"
        );
    }

    /// The shell builds one holder and hands it to whichever engine it selected. Both shapes project
    /// that holder's snapshot verbatim — the source object is not decided by the engine, so a fixture
    /// and a serial link given the same state cannot disagree.
    #[test]
    fn both_engine_shapes_bind_the_source_holder_the_shell_built() {
        let state = SourceState::new();
        assert!(state.publish(&FetchOutcome::claim(SourceClaim::Live { total_power_w: None })));
        let mut serial = build_engine_with_source(Arc::clone(&state), true);
        assert_eq!(serial.engine(), Engine::Serial);
        assert_eq!(serial.tick().source, state.snapshot_dto());
        assert_eq!(serial.tick().source.status, crate::source_state::SourceStatus::Live);

        #[cfg(debug_assertions)]
        {
            let mut fixture = build_engine_with_source(Arc::clone(&state), false);
            assert_eq!(fixture.engine(), Engine::Mock);
            assert_eq!(fixture.tick().source, state.snapshot_dto());
            assert_eq!(fixture.tick().source.status, crate::source_state::SourceStatus::Live);
        }
    }

    /// The release-exclusion half of D3, as a source pin: `main.rs` declares the fixture module only
    /// under `cfg(debug_assertions)`, and the module itself is inert even if it were declared. The
    /// binary-level proof is the marker count in the gate table (§9 of `M2-CONTRACT`): debug 1/1/1,
    /// release 0/0/0. This case keeps the declaration from being loosened in review.
    #[test]
    fn the_fixture_module_and_its_markers_are_declared_debug_only() {
        // Normalized because this pin reads the bytes on disk: a Windows checkout may
        // hand `include_str!` CRLF while the source literal is written with LF.
        let main = include_str!("main.rs").replace("\r\n", "\n");
        assert!(
            main.contains("#[cfg(debug_assertions)]\nmod fixture;"),
            "main.rs no longer gates the fixture module behind debug_assertions"
        );
        let fixture = include_str!("fixture.rs");
        assert!(
            fixture.starts_with("#![cfg(debug_assertions)]"),
            "fixture.rs is no longer inert outside a debug build"
        );
        for marker in ["FIXTURE-M1", "FIXTURE-CTRL", "FIXTURE-SOURCE"] {
            assert!(
                fixture.contains(marker),
                "the debug fixture's `{marker}` marker moved; the release marker count no longer measures it"
            );
        }
    }

    /// The sidecar data plane's constraints, read off the production source rather than promised in
    /// prose: no process spawn (D1 — this is a pipe client), no exit-code path (D10), no file write,
    /// and the source slot carries exactly its seven keys, with the reading last.
    #[test]
    fn the_sidecar_pipeline_starts_no_process_reads_no_exit_code_and_writes_no_file() {
        fn production(text: &'static str) -> &'static str {
            text.split("#[cfg(test)]").next().unwrap_or(text)
        }
        for (name, text) in [
            ("engine.rs", include_str!("engine.rs")),
            ("source_state.rs", include_str!("source_state.rs")),
            ("fixture.rs", include_str!("fixture.rs")),
            ("main.rs", include_str!("main.rs")),
        ] {
            let body = production(text);
            for forbidden in [
                "Command::new",
                "std::process",
                "exit_code",
                "ExitCode",
                "TerminateProcess",
                "File::create",
                "fs::write",
                "OpenOptions",
            ] {
                assert!(
                    !body.contains(forbidden),
                    "{name} contains `{forbidden}`: the sidecar pipeline must not spawn a process, read an exit code or write a file"
                );
            }
        }
        assert_eq!(
            crate::source_state::SOURCE_KEYS.len(),
            7,
            "the source slot grew or lost a key; the reading fits the seven-key shape"
        );
        assert_eq!(
            crate::source_state::SOURCE_KEYS.last(),
            Some(&"power_w"),
            "the power reading must be the appended key, after the six availability/handshake keys"
        );
        assert!(
            !crate::source_state::SOURCE_KEYS.iter().any(|key| key.contains("exit")),
            "an exit-code key entered the source shape"
        );
    }
}
