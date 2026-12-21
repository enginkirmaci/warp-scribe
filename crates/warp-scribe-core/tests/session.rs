//! T17: the dictation session state machine with a fake microphone, provider
//! connector, injector and effects, plus a scripted process failure smoke
//! test. No live API, microphone, fcitx5 or compositor is used.
//!
//! Ported from omarchy-scribe's `tests/session.rs` and `tests/session_failures.rs`
//! (MIT; see NOTICE), adapted to the new provider/router/spool seams.

use std::collections::VecDeque;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;

#[cfg(unix)]
use warp_scribe_core::audio::PwRecord;
use warp_scribe_core::audio::{AudioError, AudioFuture, SoundSource};
use warp_scribe_core::inject::{DictationVerb, InjectError, StartOutcome, StopOutcome};
use warp_scribe_core::paths::Paths;
use warp_scribe_core::provider::{
    BatchError, BatchTranscript, ProviderError, ServerError, TranscriptEvent,
};
use warp_scribe_core::recovery::RetryAction;
use warp_scribe_core::session::{
    Connector, Phase, Pump, PwRecordFactory, RealtimeConnector, Session, SessionConfig,
    SessionEffects, SessionError, SessionInjector, Snapshot, SourceFactory, Transcriber,
};
use warp_scribe_core::settings::{ClipboardMode, DictationMode, Engine, InjectMode, Settings};
use warp_scribe_core::spool::Spool;
use warp_scribe_core::tones::{PlayFuture, Playback as CuePlayback, TonePlayer};

type Chunk = Result<Option<Vec<i16>>, AudioError>;
type Event = Result<TranscriptEvent, ProviderError>;

struct ChannelSource {
    chunks: mpsc::UnboundedReceiver<Chunk>,
}

impl SoundSource for ChannelSource {
    fn next_chunk<'a>(&'a mut self) -> AudioFuture<'a, Result<Option<Vec<i16>>, AudioError>> {
        Box::pin(async move {
            match self.chunks.recv().await {
                Some(chunk) => chunk,
                None => Ok(None),
            }
        })
    }

    fn stop<'a>(&'a mut self) -> AudioFuture<'a, ()> {
        Box::pin(async move {})
    }
}

struct ChannelFactory {
    source: Option<ChannelSource>,
    open_error: Option<AudioError>,
    order: Arc<Mutex<Vec<String>>>,
    applied: Arc<Mutex<Vec<Settings>>>,
}

impl SourceFactory for ChannelFactory {
    type Source = ChannelSource;

    fn open(&mut self) -> Result<Self::Source, AudioError> {
        self.order.lock().unwrap().push("open".to_string());
        if let Some(error) = &self.open_error {
            return Err(error.clone());
        }
        self.source.take().ok_or(AudioError::Missing)
    }

    fn apply_settings(&mut self, settings: &Settings) {
        self.applied.lock().unwrap().push(settings.clone());
    }
}

struct FakeClient {
    events: mpsc::UnboundedReceiver<Event>,
    sent: Arc<Mutex<Vec<Vec<i16>>>>,
    keyterms: Arc<Mutex<Vec<Vec<String>>>>,
    drained: Vec<String>,
    drain_hang: bool,
    drain_started: Option<mpsc::UnboundedSender<()>>,
}

impl Transcriber for FakeClient {
    async fn send_audio(&mut self, samples: &[i16]) -> Result<(), ProviderError> {
        self.sent.lock().unwrap().push(samples.to_vec());
        Ok(())
    }

    async fn next_event(&mut self) -> Result<Option<TranscriptEvent>, ProviderError> {
        match self.events.recv().await {
            Some(Ok(event)) => Ok(Some(event)),
            Some(Err(error)) => Err(error),
            None => Ok(None),
        }
    }

    fn stop_and_drain<'a>(
        &'a mut self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Vec<String>, ProviderError>> + Send + 'a>,
    > {
        Box::pin(async move {
            if let Some(started) = &self.drain_started {
                let _ = started.send(());
            }
            if self.drain_hang {
                std::future::pending::<()>().await;
            }
            Ok(std::mem::take(&mut self.drained))
        })
    }

    async fn update_keyterms(&mut self, keyterms: &[String]) -> Result<(), ProviderError> {
        self.keyterms.lock().unwrap().push(keyterms.to_vec());
        Ok(())
    }

    async fn close(&mut self) {}
}

struct FakeConnector {
    client: Option<FakeClient>,
    reconnect_clients: VecDeque<FakeClient>,
    reconnects: Arc<Mutex<Vec<Option<String>>>>,
    connect_calls: Arc<Mutex<usize>>,
    batch_calls: Arc<Mutex<Vec<String>>>,
    batch_fail: bool,
    batch_hang: bool,
    delay: Duration,
    reconnect_delay: Duration,
    fail: bool,
    reconnect_fail: bool,
    reconnect_started: Option<mpsc::UnboundedSender<()>>,
    applied: Arc<Mutex<Vec<Settings>>>,
    batch_text: String,
}

impl Connector for FakeConnector {
    type Client = FakeClient;

    async fn connect(&mut self) -> Result<Self::Client, ProviderError> {
        *self.connect_calls.lock().unwrap() += 1;
        tokio::time::sleep(self.delay).await;
        if self.fail {
            return Err(ProviderError::Connect("no network".to_string()));
        }
        self.client
            .take()
            .or_else(|| self.reconnect_clients.pop_front())
            .ok_or_else(|| ProviderError::Connect("the fake connector was used twice".to_string()))
    }

    async fn reconnect(
        &mut self,
        previous_text: Option<String>,
    ) -> Result<Self::Client, ProviderError> {
        self.reconnects.lock().unwrap().push(previous_text);
        if let Some(started) = &self.reconnect_started {
            let _ = started.send(());
        }
        tokio::time::sleep(self.reconnect_delay).await;
        if self.reconnect_fail {
            return Err(ProviderError::Connect(
                "the fake connector does not reconnect".to_string(),
            ));
        }
        self.reconnect_clients
            .pop_front()
            .ok_or_else(|| ProviderError::Connect("no reconnect client".to_string()))
    }

    fn apply_settings(&mut self, settings: &Settings) {
        self.applied.lock().unwrap().push(settings.clone());
    }

    async fn transcribe_batch(
        &mut self,
        _file_name: &str,
        _wav: &[u8],
    ) -> Result<BatchTranscript, BatchError> {
        Ok(BatchTranscript {
            text: self.batch_text.clone(),
            model: "scribe_v3".to_string(),
        })
    }

    fn batch_task(
        &mut self,
        file_name: String,
        wav: Vec<u8>,
    ) -> warp_scribe_core::session::BatchTask {
        self.batch_calls.lock().unwrap().push(file_name);
        warp_scribe_core::audio::parse_wav(&wav).expect("the batch take sends a finished WAV");
        if self.batch_hang {
            return Box::pin(async {
                std::future::pending::<Result<BatchTranscript, BatchError>>().await
            });
        }
        if self.batch_fail {
            return Box::pin(async { Err(BatchError::ServerError { status: 500 }) });
        }
        let text = self.batch_text.clone();
        Box::pin(async move {
            Ok(BatchTranscript {
                text,
                model: "scribe_v3".to_string(),
            })
        })
    }
}

#[derive(Clone, Default)]
struct FakeInjector {
    calls: Arc<Mutex<Vec<String>>>,
    fail_commit: bool,
    applied: Arc<Mutex<Vec<Settings>>>,
    deliveries: Arc<Mutex<Vec<String>>>,
    stop_outcome: Arc<Mutex<Option<StopOutcome>>>,
    delivery: Arc<Mutex<Option<StopOutcome>>>,
    delivery_fails: bool,
}

impl FakeInjector {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl SessionInjector for FakeInjector {
    async fn start(&mut self, verb: DictationVerb) -> Result<StartOutcome, InjectError> {
        self.calls.lock().unwrap().push(format!("start:{verb:?}"));
        Ok(StartOutcome::Live)
    }

    async fn partial(&mut self, text: &str) -> Result<(), InjectError> {
        self.calls.lock().unwrap().push(format!("partial:{text}"));
        Ok(())
    }

    async fn commit(&mut self, text: &str) -> Result<(), InjectError> {
        self.calls.lock().unwrap().push(format!("commit:{text}"));
        if self.fail_commit {
            return Err(InjectError::FocusLost);
        }
        Ok(())
    }

    async fn stop(&mut self) -> Result<StopOutcome, InjectError> {
        self.calls.lock().unwrap().push("stop".to_string());
        Ok(self
            .stop_outcome
            .lock()
            .unwrap()
            .unwrap_or(StopOutcome::Committed))
    }

    async fn cancel(&mut self) {
        self.calls.lock().unwrap().push("cancel".to_string());
    }

    async fn abort(&mut self) -> Result<(), InjectError> {
        self.calls.lock().unwrap().push("abort".to_string());
        Ok(())
    }

    fn apply_settings(&mut self, settings: &Settings) {
        self.applied.lock().unwrap().push(settings.clone());
    }

    async fn deliver_recovered(&mut self, text: &str) -> Result<StopOutcome, InjectError> {
        self.deliveries.lock().unwrap().push(text.to_string());
        if self.delivery_fails {
            return Err(InjectError::Paste("no clipboard owner".to_string()));
        }
        Ok(self
            .delivery
            .lock()
            .unwrap()
            .unwrap_or(StopOutcome::Committed))
    }
}

#[derive(Clone, Default)]
struct FakeEffects {
    calls: Arc<Mutex<Vec<String>>>,
    panels: Arc<Mutex<Vec<String>>>,
    histories: Arc<Mutex<Vec<(String, u128)>>>,
    /// The order of the calls that bracket the microphone, shared with the
    /// source factory so one list shows "pause, open, listening".
    order: Arc<Mutex<Vec<String>>>,
    applied: Arc<Mutex<Vec<Settings>>>,
}

impl FakeEffects {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn panels(&self) -> Vec<String> {
        self.panels.lock().unwrap().clone()
    }

    fn histories(&self) -> Vec<(String, u128)> {
        self.histories.lock().unwrap().clone()
    }
}

impl SessionEffects for FakeEffects {
    async fn before_recording(&mut self) {
        self.calls
            .lock()
            .unwrap()
            .push("before_recording".to_string());
        self.order
            .lock()
            .unwrap()
            .push("before_recording".to_string());
    }

    async fn listening(&mut self) {
        self.calls.lock().unwrap().push("listening".to_string());
        self.order.lock().unwrap().push("listening".to_string());
    }

    async fn partial(&mut self, text: &str) {
        self.calls.lock().unwrap().push(format!("partial:{text}"));
    }

    async fn transcribing(&mut self) {
        self.calls.lock().unwrap().push("transcribing".to_string());
    }

    async fn done(&mut self) {
        self.calls.lock().unwrap().push("done".to_string());
    }

    async fn history(&mut self, text: &str, duration: Duration) {
        self.calls.lock().unwrap().push(format!("history:{text}"));
        self.histories
            .lock()
            .unwrap()
            .push((text.to_string(), duration.as_millis()));
    }

    async fn no_speech(&mut self) {
        self.calls.lock().unwrap().push("no_speech".to_string());
    }

    async fn error(&mut self, message: &str) {
        self.calls.lock().unwrap().push(format!("error:{message}"));
    }

    async fn heartbeat(&mut self) {
        self.calls.lock().unwrap().push("heartbeat".to_string());
    }

    async fn panel(&mut self, snapshot: &Snapshot) {
        self.panels.lock().unwrap().push(format!(
            "{}:{:?}",
            snapshot.phase.as_str(),
            snapshot.last_transcript
        ));
    }

    fn apply_settings(&mut self, settings: &Settings) {
        self.applied.lock().unwrap().push(settings.clone());
    }
}

#[derive(Clone)]
struct Options {
    model: String,
    connect_delay: Duration,
    reconnect_delay: Duration,
    fail_connect: bool,
    reconnect_fail: bool,
    open_error: Option<AudioError>,
    reconnect_context: bool,
    heartbeat: Duration,
    reconnect_clients: usize,
    drain_hang: bool,
    fail_commit: bool,
    delivery_fails: bool,
    batch_text: Option<String>,
    mode: DictationMode,
    batch_fail: bool,
    batch_hang: bool,
    drained: Vec<String>,
    drain_timeout: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            model: "scribe_v3_live".to_string(),
            connect_delay: Duration::ZERO,
            reconnect_delay: Duration::ZERO,
            fail_connect: false,
            reconnect_fail: false,
            open_error: None,
            reconnect_context: true,
            heartbeat: Duration::from_secs(60),
            reconnect_clients: 1,
            drain_hang: false,
            fail_commit: false,
            delivery_fails: false,
            batch_text: None,
            mode: DictationMode::Live,
            batch_fail: false,
            batch_hang: false,
            drained: Vec::new(),
            drain_timeout: Duration::from_secs(4),
        }
    }
}

struct Harness {
    session: Session<ChannelFactory, FakeConnector, FakeInjector, FakeEffects>,
    chunks: mpsc::UnboundedSender<Chunk>,
    events: mpsc::UnboundedSender<Event>,
    reconnect_events: Vec<mpsc::UnboundedSender<Event>>,
    reconnects: Arc<Mutex<Vec<Option<String>>>>,
    connect_calls: Arc<Mutex<usize>>,
    batch_calls: Arc<Mutex<Vec<String>>>,
    sent: Arc<Mutex<Vec<Vec<i16>>>>,
    reconnect_sent: Vec<Arc<Mutex<Vec<Vec<i16>>>>>,
    keyterms: Arc<Mutex<Vec<Vec<String>>>>,
    reconnect_started: Option<mpsc::UnboundedReceiver<()>>,
    drain_started: Option<mpsc::UnboundedReceiver<()>>,
    injector: FakeInjector,
    effects: FakeEffects,
    order: Arc<Mutex<Vec<String>>>,
    factory_applied: Arc<Mutex<Vec<Settings>>>,
    connector_applied: Arc<Mutex<Vec<Settings>>>,
    _recordings: tempfile::TempDir,
}

fn harness(options: Options) -> Harness {
    let recordings = tempfile::TempDir::new().unwrap();
    let (chunk_tx, chunk_rx) = mpsc::unbounded_channel();
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    let reconnects = Arc::new(Mutex::new(Vec::new()));
    let connect_calls = Arc::new(Mutex::new(0));
    let batch_calls = Arc::new(Mutex::new(Vec::new()));
    let sent = Arc::new(Mutex::new(Vec::new()));
    let keyterms = Arc::new(Mutex::new(Vec::new()));
    let injector = FakeInjector {
        fail_commit: options.fail_commit,
        delivery_fails: options.delivery_fails,
        ..FakeInjector::default()
    };
    let order = Arc::new(Mutex::new(Vec::new()));
    let effects = FakeEffects {
        order: order.clone(),
        ..FakeEffects::default()
    };
    let (drain_tx, drain_rx) = if options.drain_hang {
        let (tx, rx) = mpsc::unbounded_channel();
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };
    let client = FakeClient {
        events: event_rx,
        sent: sent.clone(),
        keyterms: keyterms.clone(),
        drained: options.drained,
        drain_hang: options.drain_hang,
        drain_started: drain_tx,
    };
    let source = ChannelSource { chunks: chunk_rx };

    let factory_applied = Arc::new(Mutex::new(Vec::new()));
    let connector_applied = Arc::new(Mutex::new(Vec::new()));
    let (reconnect_started_tx, reconnect_started_rx) = mpsc::unbounded_channel();
    let mut reconnect_clients = VecDeque::new();
    let mut reconnect_events = Vec::new();
    let mut reconnect_sent = Vec::new();
    for _ in 0..options.reconnect_clients {
        let (tx, rx) = mpsc::unbounded_channel();
        let client_sent = Arc::new(Mutex::new(Vec::new()));
        reconnect_clients.push_back(FakeClient {
            events: rx,
            sent: client_sent.clone(),
            keyterms: keyterms.clone(),
            drained: Vec::new(),
            drain_hang: false,
            drain_started: None,
        });
        reconnect_events.push(tx);
        reconnect_sent.push(client_sent);
    }

    let session = Session::new(
        ChannelFactory {
            source: Some(source),
            open_error: options.open_error,
            order: order.clone(),
            applied: factory_applied.clone(),
        },
        FakeConnector {
            client: Some(client),
            reconnect_clients,
            reconnects: reconnects.clone(),
            connect_calls: connect_calls.clone(),
            batch_calls: batch_calls.clone(),
            batch_fail: options.batch_fail,
            batch_hang: options.batch_hang,
            delay: options.connect_delay,
            reconnect_delay: options.reconnect_delay,
            fail: options.fail_connect,
            reconnect_fail: options.reconnect_fail,
            reconnect_started: Some(reconnect_started_tx),
            applied: connector_applied.clone(),
            batch_text: options
                .batch_text
                .clone()
                .unwrap_or_else(|| "retry metni".to_string()),
        },
        injector.clone(),
        effects.clone(),
        SessionConfig {
            model: options.model.clone(),
            mode: options.mode,
            reconnect_context: options.reconnect_context,
            recordings_dir: recordings.path().join("recordings"),
            heartbeat: options.heartbeat,
            drain_timeout: options.drain_timeout,
            cue_player: None,
        },
    );

    Harness {
        session,
        chunks: chunk_tx,
        events: event_tx,
        reconnect_events,
        reconnects,
        connect_calls,
        batch_calls,
        sent,
        reconnect_sent,
        keyterms,
        reconnect_started: Some(reconnect_started_rx),
        drain_started: drain_rx,
        injector,
        effects,
        order,
        factory_applied,
        connector_applied,
        _recordings: recordings,
    }
}

struct RecordingCues {
    cues: mpsc::UnboundedSender<String>,
}

impl CuePlayback for RecordingCues {
    fn play<'a>(&'a self, path: &'a std::path::Path) -> PlayFuture<'a> {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let cues = self.cues.clone();
        Box::pin(async move {
            let _ = cues.send(name);
            Ok(())
        })
    }
}

fn tone_player(
    dir: &std::path::Path,
    enabled: bool,
) -> (TonePlayer, mpsc::UnboundedReceiver<String>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let player = TonePlayer::at(
        dir.join("cues"),
        enabled,
        Arc::new(RecordingCues { cues: tx }),
    );
    (player, rx)
}

fn chunk(first: i16) -> Vec<i16> {
    let mut chunk = vec![0i16; 1_600];
    chunk[0] = first;
    chunk
}

fn started(harness: &Harness) {
    harness
        .events
        .send(Ok(TranscriptEvent::SessionStarted {
            session_id: "s-1".to_string(),
        }))
        .unwrap();
}

fn send_event(events: &mpsc::UnboundedSender<Event>, event: TranscriptEvent) {
    events.send(Ok(event)).unwrap();
}

fn push_chunk(chunks: &mpsc::UnboundedSender<Chunk>, first: i16) {
    chunks.send(Ok(Some(chunk(first)))).unwrap();
}

// ---------------------------------------------------------------------------
// State-machine behaviour
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_media_is_stopped_before_the_microphone_opens() {
    let harness = harness(Options::default());
    started(&harness);

    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();

    assert_eq!(
        harness.order.lock().unwrap().clone(),
        vec!["before_recording", "open", "listening"],
        "the pause must be confirmed before capture and before the card"
    );
}

#[tokio::test]
async fn pre_roll_is_capped_and_flushed_before_live_audio() {
    let harness = harness(Options {
        connect_delay: Duration::from_millis(30),
        drained: vec!["son".to_string()],
        ..Options::default()
    });
    for index in 0..25 {
        push_chunk(&harness.chunks, index);
    }
    started(&harness);

    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    assert_eq!(session.status().phase, Phase::Recording);

    {
        let sent = harness.sent.lock().unwrap();
        assert_eq!(sent.len(), 20, "pre-roll is capped at two seconds");
        assert_eq!(sent[0][0], 5);
        assert_eq!(sent[19][0], 24);
    }

    let spool_before_stop = session.status().spool.clone().unwrap();
    assert!(spool_before_stop.exists());

    send_event(&harness.events, TranscriptEvent::Partial("mer".to_string()));
    send_event(
        &harness.events,
        TranscriptEvent::Committed("merhaba".to_string()),
    );
    send_event(
        &harness.events,
        TranscriptEvent::Committed("dünya".to_string()),
    );
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);

    let snapshot = session.stop().await.unwrap();
    assert_eq!(snapshot.phase, Phase::Idle);
    assert_eq!(
        snapshot.last_transcript.as_deref(),
        Some("merhaba dünya son")
    );
    assert!(!spool_before_stop.exists());
    assert!(snapshot.spool.is_none());

    assert_eq!(
        harness.injector.calls(),
        vec![
            "start:Toggle".to_string(),
            "partial:mer".to_string(),
            "commit:merhaba".to_string(),
            "commit:dünya".to_string(),
            "commit:son".to_string(),
            "stop".to_string(),
        ]
    );
    assert_eq!(
        harness.effects.calls(),
        vec![
            "before_recording".to_string(),
            "listening".to_string(),
            "partial:mer".to_string(),
            "transcribing".to_string(),
            "history:merhaba dünya son".to_string(),
            "done".to_string(),
        ]
    );
    let histories = harness.effects.histories();
    assert_eq!(histories.len(), 1);
    assert_eq!(histories[0].0, "merhaba dünya son");
    assert!(histories[0].1 > 0);

    let panels = harness.effects.panels();
    assert_eq!(panels.first().map(String::as_str), Some("connecting:None"));
    assert!(panels.iter().any(|panel| panel == "recording:None"));
    assert!(
        panels
            .iter()
            .any(|panel| panel == "idle:Some(\"merhaba dünya son\")"),
        "{panels:?}"
    );
}

#[tokio::test]
async fn local_whisper_keeps_all_speech_captured_while_the_model_connects() {
    let harness = harness(Options {
        model: "whisper-medium".to_string(),
        connect_delay: Duration::from_millis(30),
        drained: vec!["local tail".to_string()],
        ..Options::default()
    });
    // Five seconds of speech arrive while the in-process model is still
    // loading. The cloud-tuned two-second ring would drop the first three
    // seconds; the local engine must receive every chunk in order.
    for index in 0..50 {
        push_chunk(&harness.chunks, index);
    }
    started(&harness);

    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    assert_eq!(session.status().phase, Phase::Recording);
    {
        let sent = harness.sent.lock().unwrap();
        assert_eq!(sent.len(), 50, "all local connect pre-roll is replayed");
        assert_eq!(sent[0][0], 0);
        assert_eq!(sent[49][0], 49);
    }

    send_event(
        &harness.events,
        TranscriptEvent::Committed("local result".to_string()),
    );
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    let snapshot = session.stop().await.unwrap();
    assert_eq!(
        snapshot.last_transcript.as_deref(),
        Some("local result local tail")
    );
}

#[tokio::test]
async fn a_dropped_socket_reconnects_with_the_transcript_tail() {
    let harness = harness(Options::default());
    started(&harness);
    send_event(
        &harness.events,
        TranscriptEvent::Committed("merhaba dünya".to_string()),
    );
    send_event(
        &harness.events,
        TranscriptEvent::Partial("bugün".to_string()),
    );

    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    session.pump().await.unwrap();
    session.pump().await.unwrap();
    assert_eq!(
        session.status().last_transcript.as_deref(),
        Some("merhaba dünya")
    );

    // The server hangs up: the event channel closes, `recv` returns None.
    drop(harness.events);
    send_event(
        &harness.reconnect_events[0],
        TranscriptEvent::SessionStarted {
            session_id: "s-2".to_string(),
        },
    );

    session.pump().await.unwrap();
    assert_eq!(session.status().phase, Phase::Recording);
    assert_eq!(
        harness.reconnects.lock().unwrap().clone(),
        vec![Some("merhaba dünya bugün".to_string())],
        "the reconnected session must get the committed tail plus the partial"
    );

    push_chunk(&harness.chunks, 7);
    session.pump().await.unwrap();
    assert_eq!(
        harness.reconnect_sent[0].lock().unwrap().last().unwrap()[0],
        7,
        "live audio after reconnect goes to the new socket"
    );
}

#[tokio::test]
async fn reconnect_context_can_be_disabled() {
    let harness = harness(Options {
        reconnect_context: false,
        ..Options::default()
    });
    started(&harness);
    send_event(
        &harness.events,
        TranscriptEvent::Committed("merhaba".to_string()),
    );
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    session.pump().await.unwrap();
    drop(harness.events);
    send_event(
        &harness.reconnect_events[0],
        TranscriptEvent::SessionStarted {
            session_id: "s-2".to_string(),
        },
    );
    session.pump().await.unwrap();
    assert_eq!(harness.reconnects.lock().unwrap().clone(), vec![None]);
}

#[tokio::test]
async fn reconnect_gap_replay_is_capped_and_starts_after_session_started() {
    let harness = harness(Options {
        reconnect_delay: Duration::from_millis(40),
        ..Options::default()
    });
    started(&harness);
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    drop(harness.events);
    send_event(
        &harness.reconnect_events[0],
        TranscriptEvent::SessionStarted {
            session_id: "s-2".to_string(),
        },
    );
    let mut reconnect_started = harness.reconnect_started.unwrap();
    let mut pump = Box::pin(session.pump());
    tokio::select! {
        result = &mut pump => panic!("pump finished too early: {result:?}"),
        _ = reconnect_started.recv() => {}
    }
    for index in 0..25 {
        push_chunk(&harness.chunks, index);
    }
    assert_eq!(pump.await.unwrap(), Pump::Continue);
    let sent = harness.reconnect_sent[0].lock().unwrap();
    assert_eq!(sent.len(), 20, "gap replay is capped at two seconds");
    assert_eq!(sent[0][0], 5);
    assert_eq!(sent[19][0], 24);
}

#[tokio::test]
async fn repeated_drops_fail_the_take_and_keep_the_spool() {
    let harness = harness(Options {
        reconnect_clients: 2,
        ..Options::default()
    });
    started(&harness);
    let mut session = harness.session;
    let mut reconnect_events = harness.reconnect_events;
    session.start(DictationVerb::Toggle).await.unwrap();
    let spool = session.status().spool.unwrap();
    drop(harness.events);

    send_event(
        &reconnect_events[0],
        TranscriptEvent::SessionStarted {
            session_id: "s-2".to_string(),
        },
    );
    session.pump().await.unwrap();
    drop(reconnect_events.remove(0));
    send_event(
        &reconnect_events[0],
        TranscriptEvent::SessionStarted {
            session_id: "s-3".to_string(),
        },
    );
    session.pump().await.unwrap();
    drop(reconnect_events.remove(0));

    let error = session.pump().await.unwrap_err();
    assert!(
        matches!(error, SessionError::Closed),
        "expected the reconnect limit to fail the take, got {error:?}"
    );
    assert_eq!(session.phase(), Phase::Error);
    assert!(
        session
            .status()
            .last_error
            .as_deref()
            .unwrap()
            .contains("closed before it started")
    );
    assert!(spool.exists(), "the WAV stays for retry-last");
    assert!(harness.injector.calls().contains(&"abort".to_string()));
}

#[tokio::test]
async fn a_successful_take_deletes_its_wav_and_writes_no_sidecar() {
    let harness = harness(Options {
        drained: vec!["son".to_string()],
        ..Options::default()
    });
    started(&harness);
    send_event(
        &harness.events,
        TranscriptEvent::Committed("tamam".to_string()),
    );
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    let path = session.status().spool.clone().unwrap();
    assert!(path.exists());
    let snapshot = session.stop().await.unwrap();
    assert_eq!(snapshot.phase, Phase::Idle);
    assert!(snapshot.spool.is_none());
    assert!(!path.exists(), "successful audio is not retained");
    assert!(
        !path.with_extension("txt").exists(),
        "no transcript sidecar is retained"
    );
    assert_eq!(snapshot.last_transcript.as_deref(), Some("tamam son"));
}

#[tokio::test]
async fn batch_mode_records_the_whole_take_and_transcribes_it_once() {
    let harness = harness(Options {
        mode: DictationMode::Batch,
        batch_text: Some("merhaba dünya".to_string()),
        ..Options::default()
    });
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    assert_eq!(session.status().phase, Phase::Recording);
    assert_eq!(
        *harness.connect_calls.lock().unwrap(),
        0,
        "batch mode opens no live socket"
    );
    push_chunk(&harness.chunks, 1);
    push_chunk(&harness.chunks, 2);
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    assert!(
        harness.sent.lock().unwrap().is_empty(),
        "no audio is streamed while recording"
    );
    let path = session.status().spool.clone().unwrap();
    assert!(path.exists());

    let snapshot = session.stop().await.unwrap();
    assert_eq!(snapshot.phase, Phase::Idle);
    assert_eq!(snapshot.last_transcript.as_deref(), Some("merhaba dünya"));
    assert!(snapshot.spool.is_none());
    assert!(!path.exists(), "a successful batch take deletes its WAV");
    let batch_calls = harness.batch_calls.lock().unwrap().clone();
    assert_eq!(batch_calls.len(), 1);
    assert!(batch_calls[0].ends_with(".wav"));
    assert_eq!(
        harness.injector.calls(),
        vec![
            "start:Toggle".to_string(),
            "commit:merhaba dünya".to_string(),
            "stop".to_string(),
        ]
    );
    assert_eq!(
        harness.effects.calls(),
        vec![
            "before_recording".to_string(),
            "listening".to_string(),
            "transcribing".to_string(),
            "history:merhaba dünya".to_string(),
            "done".to_string(),
        ]
    );
    let panels = harness.effects.panels();
    assert!(panels.contains(&"recording:None".to_string()), "{panels:?}");
    assert!(
        panels.contains(&"finalising:None".to_string()),
        "{panels:?}"
    );
}

#[tokio::test]
async fn batch_mode_failure_keeps_the_spool_and_reports_the_error() {
    let harness = harness(Options {
        mode: DictationMode::Batch,
        batch_fail: true,
        ..Options::default()
    });
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    push_chunk(&harness.chunks, 1);
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    let path = session.status().spool.clone().unwrap();
    let error = session.stop().await.unwrap_err();
    assert!(matches!(
        error,
        SessionError::Batch(BatchError::ServerError { status: 500 })
    ));
    let snapshot = session.status();
    assert_eq!(snapshot.phase, Phase::Error);
    assert_eq!(snapshot.spool.as_deref(), Some(path.as_path()));
    assert!(path.exists(), "a failed batch take keeps its WAV for retry");
    assert!(
        snapshot
            .last_error
            .as_deref()
            .is_some_and(|message| message.contains("server error")),
        "{:?}",
        snapshot.last_error
    );
    assert_eq!(
        harness.injector.calls(),
        vec!["start:Toggle".to_string(), "abort".to_string()]
    );
    assert!(
        harness
            .effects
            .calls()
            .iter()
            .any(|call| call.starts_with("error:")),
        "{:?}",
        harness.effects.calls()
    );
}

#[tokio::test]
async fn batch_mode_empty_transcript_is_no_speech_and_deletes_the_spool() {
    let harness = harness(Options {
        mode: DictationMode::Batch,
        batch_text: Some("   ".to_string()),
        ..Options::default()
    });
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    push_chunk(&harness.chunks, 1);
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    let path = session.status().spool.clone().unwrap();
    let snapshot = session.stop().await.unwrap();
    assert_eq!(snapshot.phase, Phase::Idle);
    assert!(snapshot.last_transcript.is_none());
    assert!(snapshot.spool.is_none());
    assert!(!path.exists());
    assert!(harness.effects.calls().contains(&"no_speech".to_string()));
    assert!(
        !harness
            .effects
            .calls()
            .iter()
            .any(|call| call.starts_with("history:"))
    );
}

#[tokio::test]
async fn a_partial_never_commits_text() {
    let harness = harness(Options::default());
    started(&harness);
    send_event(
        &harness.events,
        TranscriptEvent::Partial("yarım".to_string()),
    );
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    assert!(
        !harness
            .injector
            .calls()
            .iter()
            .any(|call| call.starts_with("commit:"))
    );
    assert!(session.status().last_transcript.is_none());
}

#[tokio::test]
async fn a_quiet_session_heartbeats_the_current_card() {
    let harness = harness(Options {
        heartbeat: Duration::from_millis(20),
        ..Options::default()
    });
    started(&harness);
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    assert!(harness.effects.calls().contains(&"heartbeat".to_string()));
}

#[tokio::test]
async fn repeated_start_while_recording_is_idempotent() {
    let harness = harness(Options::default());
    started(&harness);
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    session.start(DictationVerb::Toggle).await.unwrap();
    assert_eq!(
        harness
            .injector
            .calls()
            .iter()
            .filter(|call| call.starts_with("start:"))
            .count(),
        1
    );
}

#[tokio::test]
async fn stop_is_idempotent() {
    let harness = harness(Options::default());
    started(&harness);
    send_event(
        &harness.events,
        TranscriptEvent::Committed("metin".to_string()),
    );
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    session.pump().await.unwrap();
    session.stop().await.unwrap();
    session.stop().await.unwrap();
    let calls = harness.effects.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.as_str() == "transcribing")
            .count(),
        1
    );
}

#[tokio::test]
async fn start_while_finalizing_is_busy_without_aborting_the_take() {
    let harness = harness(Options {
        drain_hang: true,
        ..Options::default()
    });
    started(&harness);
    let mut session = harness.session;
    let mut drain_started = harness.drain_started.unwrap();
    session.start(DictationVerb::Toggle).await.unwrap();
    let spool = session.status().spool.unwrap();
    {
        let stop = session.stop();
        tokio::pin!(stop);
        tokio::select! {
            result = &mut stop => panic!("stop finished unexpectedly: {result:?}"),
            _ = drain_started.recv() => {}
        }
    }
    assert_eq!(session.phase(), Phase::Finalising);
    let error = session.start(DictationVerb::Toggle).await.unwrap_err();
    assert!(matches!(error, SessionError::Busy), "{error:?}");
    assert!(error.to_string().contains("already running"));
    assert_eq!(session.phase(), Phase::Finalising);
    assert_eq!(session.status().last_error, None);
    assert!(spool.exists());
}

#[tokio::test]
async fn stop_capture_returns_while_the_drain_task_finishes_later() {
    let harness = harness(Options::default());
    started(&harness);
    send_event(
        &harness.events,
        TranscriptEvent::Committed("metin".to_string()),
    );
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    session.pump().await.unwrap();

    session.stop_capture().await.unwrap();
    assert_eq!(session.phase(), Phase::Finalising);
    assert_eq!(session.status().last_transcript.as_deref(), Some("metin"));

    assert_eq!(session.pump().await.unwrap(), Pump::Finishing);
    assert_eq!(session.phase(), Phase::Finalising);
    assert_eq!(session.pump().await.unwrap(), Pump::Finished);
    assert_eq!(session.phase(), Phase::Idle);
    assert_eq!(session.status().last_transcript.as_deref(), Some("metin"));
    assert!(harness.effects.calls().contains(&"done".to_string()));
}

#[tokio::test]
async fn a_finalising_take_heartbeats_while_the_drain_waits() {
    let harness = harness(Options {
        drain_hang: true,
        heartbeat: Duration::from_millis(20),
        ..Options::default()
    });
    started(&harness);
    let mut drain_started = harness.drain_started.unwrap();
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();

    tokio::time::timeout(Duration::from_millis(100), session.stop_capture())
        .await
        .expect("stop_capture must not wait for the drain")
        .unwrap();
    assert_eq!(session.phase(), Phase::Finalising);
    drain_started.recv().await;

    {
        let pump = session.pump();
        tokio::pin!(pump);
        tokio::select! {
            result = &mut pump => panic!("the hanging drain should not finish: {result:?}"),
            _ = tokio::time::sleep(Duration::from_millis(90)) => {}
        }
    }
    assert!(
        harness
            .effects
            .calls()
            .iter()
            .any(|call| call == "heartbeat"),
        "the overlay needs heartbeats while a local final is running"
    );
    assert_eq!(session.phase(), Phase::Finalising);
    let error = session.start(DictationVerb::Toggle).await.unwrap_err();
    assert!(matches!(error, SessionError::Busy), "{error:?}");
}

#[tokio::test]
async fn finalising_heartbeats_survive_repeated_pump_cancellation() {
    let harness = harness(Options {
        drain_hang: true,
        heartbeat: Duration::from_millis(40),
        ..Options::default()
    });
    started(&harness);
    let mut drain_started = harness.drain_started.unwrap();
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    session.stop_capture().await.unwrap();
    drain_started.recv().await;

    // The controller drops the pump future on every media tick or command.
    // Six 10 ms wakeups must not reset the 40 ms heartbeat deadline.
    for _ in 0..6 {
        let pump = session.pump();
        tokio::pin!(pump);
        tokio::select! {
            result = &mut pump => panic!("the hanging drain should not finish: {result:?}"),
            _ = tokio::time::sleep(Duration::from_millis(10)) => {}
        }
    }
    assert!(
        harness
            .effects
            .calls()
            .iter()
            .any(|call| call == "heartbeat"),
        "a cancelled/recreated pump must not postpone the finalising heartbeat forever"
    );
}

#[tokio::test]
async fn a_hanging_drain_is_bounded_and_keeps_the_spool() {
    let harness = harness(Options {
        drain_hang: true,
        drain_timeout: Duration::from_millis(50),
        ..Options::default()
    });
    started(&harness);
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    let spool = session.status().spool.unwrap();
    let started = std::time::Instant::now();
    let error = session.stop().await.unwrap_err();
    assert!(
        matches!(error, SessionError::DrainTimeout(_)),
        "expected DrainTimeout, got {error:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "stop was not bounded: {:?}",
        started.elapsed()
    );
    assert_eq!(session.phase(), Phase::Error);
    assert!(session.status().last_error.unwrap().contains("drain"));
    assert!(spool.exists(), "the WAV stays for retry-last");
    assert!(harness.injector.calls().contains(&"abort".to_string()));
}

#[tokio::test]
async fn cancel_deletes_the_spool_and_resets_the_phase() {
    let harness = harness(Options::default());
    started(&harness);
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    let spool = session.status().spool.unwrap();
    assert!(spool.exists());
    session.cancel().await;
    let snapshot = session.status();
    assert_eq!(snapshot.phase, Phase::Idle);
    assert!(snapshot.spool.is_none());
    assert!(snapshot.elapsed.is_zero());
    assert!(!spool.exists());
    assert!(harness.injector.calls().contains(&"cancel".to_string()));
}

#[tokio::test]
async fn cancel_transcription_aborts_a_local_live_final_without_delivering_it() {
    let harness = harness(Options {
        model: "whisper-medium".to_string(),
        drain_hang: true,
        ..Options::default()
    });
    started(&harness);
    let mut drain_started = harness.drain_started.unwrap();
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    let spool = session.status().spool.unwrap();
    session.stop_capture().await.unwrap();
    drain_started.recv().await.unwrap();
    assert_eq!(session.phase(), Phase::Finalising);
    assert!(
        harness
            .effects
            .calls()
            .iter()
            .any(|call| call == "transcribing")
    );

    session.cancel_transcription().await;
    let snapshot = session.status();
    assert_eq!(snapshot.phase, Phase::Idle);
    assert!(snapshot.elapsed.is_zero());
    assert!(snapshot.spool.is_none());
    assert!(snapshot.last_transcript.is_none());
    assert!(snapshot.last_error.is_none());
    assert!(!spool.exists(), "a cancelled final deletes its private WAV");
    let injector_calls = harness.injector.calls();
    assert!(injector_calls.contains(&"cancel".to_string()));
    assert!(
        !injector_calls.contains(&"stop".to_string()),
        "cancel must not copy or commit pending text"
    );
    let effects = harness.effects.calls();
    for finished in ["done", "no_speech"] {
        assert!(!effects.iter().any(|call| call == finished));
    }
    assert!(!effects.iter().any(|call| call.starts_with("history:")));
    assert!(!effects.iter().any(|call| call.starts_with("error:")));

    // The aborted background task cannot later commit into the session or
    // move it out of Idle.
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(session.phase(), Phase::Idle);
    assert!(session.status().last_transcript.is_none());
}

#[tokio::test]
async fn cancel_transcription_aborts_a_local_batch_final_and_drops_its_text() {
    let harness = harness(Options {
        model: "whisper-medium".to_string(),
        mode: DictationMode::Batch,
        batch_hang: true,
        ..Options::default()
    });
    started(&harness);
    push_chunk(&harness.chunks, 2);
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    let spool = session.status().spool.unwrap();
    session.stop_capture().await.unwrap();
    assert_eq!(session.phase(), Phase::Finalising);

    session.cancel_transcription().await;
    let snapshot = session.status();
    assert_eq!(snapshot.phase, Phase::Idle);
    assert!(snapshot.spool.is_none());
    assert!(!spool.exists());
    assert!(snapshot.last_transcript.is_none());
    assert!(harness.injector.calls().contains(&"cancel".to_string()));
    let effects = harness.effects.calls();
    assert!(!effects.iter().any(|call| call == "done"));
    assert!(!effects.iter().any(|call| call.starts_with("history:")));

    // Nothing from the aborted task can arrive later; the idle session is
    // immediately usable for another take.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(session.phase(), Phase::Idle);
    assert!(session.status().last_transcript.is_none());
}

#[tokio::test]
async fn cancel_dictation_discards_an_active_live_take_without_copying_or_history() {
    let harness = harness(Options::default());
    started(&harness);
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    assert_eq!(session.phase(), Phase::Recording);
    let spool = session.status().spool.unwrap();
    send_event(&harness.events, TranscriptEvent::Partial("sam".to_string()));
    send_event(
        &harness.events,
        TranscriptEvent::Committed("sample".to_string()),
    );
    for _ in 0..8 {
        let _ = session.pump().await.unwrap();
        if session.status().last_transcript.is_some() {
            break;
        }
    }
    assert_eq!(session.status().last_transcript.as_deref(), Some("sample"));

    session.cancel_dictation().await;
    let snapshot = session.status();
    assert_eq!(snapshot.phase, Phase::Idle);
    assert!(snapshot.spool.is_none());
    assert!(snapshot.last_transcript.is_none());
    assert!(snapshot.last_error.is_none());
    assert!(!spool.exists(), "cancelling a take deletes its private WAV");
    let injector = harness.injector.calls();
    assert!(injector.contains(&"cancel".to_string()));
    assert!(
        !injector.contains(&"stop".to_string()),
        "cancel must not copy or commit pending live text"
    );
    let effects = harness.effects.calls();
    for finished in ["done", "no_speech"] {
        assert!(!effects.iter().any(|call| call == finished));
    }
    assert!(!effects.iter().any(|call| call.starts_with("history:")));
    assert!(!effects.iter().any(|call| call.starts_with("error:")));

    // It is a real discard, not a finalisation: no drain or late result can
    // arrive, and another take can start immediately.
    assert_eq!(session.pump().await.unwrap(), Pump::Finished);
    assert_eq!(session.phase(), Phase::Idle);
    assert!(session.status().last_transcript.is_none());
}

#[tokio::test]
async fn cancel_dictation_discards_an_active_batch_take_before_local_inference() {
    let harness = harness(Options {
        model: "whisper-medium".to_string(),
        mode: DictationMode::Batch,
        batch_hang: true,
        ..Options::default()
    });
    started(&harness);
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    let spool = session.status().spool.unwrap();
    push_chunk(&harness.chunks, 2);
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    assert!(harness.batch_calls.lock().unwrap().is_empty());

    session.cancel_dictation().await;
    let snapshot = session.status();
    assert_eq!(snapshot.phase, Phase::Idle);
    assert!(snapshot.spool.is_none());
    assert!(!spool.exists());
    assert!(session.status().last_transcript.is_none());
    assert!(
        harness.batch_calls.lock().unwrap().is_empty(),
        "cancelling while recording must not start whole-file transcription"
    );
    let effects = harness.effects.calls();
    assert!(!effects.iter().any(|call| call == "done"));
    assert!(!effects.iter().any(|call| call.starts_with("history:")));
}

#[tokio::test]
async fn a_source_end_with_a_failed_drain_reports_error_and_keeps_the_spool() {
    let harness = harness(Options {
        drain_hang: true,
        drain_timeout: Duration::from_millis(50),
        ..Options::default()
    });
    started(&harness);
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    let spool = session.status().spool.unwrap();
    harness.chunks.send(Ok(None)).unwrap();

    assert_eq!(session.pump().await.unwrap(), Pump::SourceEnded);
    let error = session.stop().await.unwrap_err();
    assert!(
        matches!(error, SessionError::DrainTimeout(_)),
        "a failed drain at source end must not be reported as Finished: {error:?}"
    );
    assert_eq!(session.phase(), Phase::Error);
    assert!(spool.exists(), "the failed take keeps its WAV for retry");
    assert!(session.status().spool.is_some());
    assert!(
        harness
            .effects
            .calls()
            .iter()
            .any(|call| call.starts_with("error:")),
        "{:?}",
        harness.effects.calls()
    );
}

#[tokio::test]
async fn cancel_after_a_failure_preserves_the_kept_wav() {
    let harness = harness(Options::default());
    started(&harness);
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    let spool = session.status().spool.unwrap();
    push_chunk(&harness.chunks, 3);
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    harness
        .events
        .send(Err(ProviderError::Server(ServerError::new(
            "quota_exceeded",
        ))))
        .unwrap();
    assert!(session.pump().await.is_err());
    assert_eq!(session.phase(), Phase::Error);
    assert!(spool.exists());

    session.cancel().await;
    assert_eq!(session.phase(), Phase::Idle);
    assert!(
        spool.exists(),
        "cancel in Error must not delete the kept WAV"
    );
    assert_eq!(session.status().spool.as_deref(), Some(spool.as_path()));
}

#[tokio::test]
async fn cancel_after_abort_connecting_preserves_the_spool() {
    let harness = harness(Options {
        connect_delay: Duration::from_secs(10),
        ..Options::default()
    });
    let mut session = harness.session;
    {
        let start = session.start(DictationVerb::Toggle);
        tokio::pin!(start);
        tokio::select! {
            result = &mut start => panic!("start finished unexpectedly: {result:?}"),
            _ = tokio::time::sleep(Duration::from_millis(20)) => {}
        }
    }
    session.abort_connecting().await;
    let spool = session.status().spool.unwrap();
    assert!(spool.exists());
    session.cancel().await;
    assert_eq!(session.phase(), Phase::Idle);
    assert!(
        spool.exists(),
        "cancel in Idle must not delete the aborted take's WAV"
    );
    assert_eq!(session.status().spool.as_deref(), Some(spool.as_path()));
}

#[tokio::test]
async fn update_keyterms_reaches_the_live_client() {
    let harness = harness(Options::default());
    started(&harness);
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    session
        .update_keyterms(&["Warp".to_string(), "Scribe".to_string()])
        .await
        .unwrap();
    assert_eq!(
        harness.keyterms.lock().unwrap().clone(),
        vec![vec!["Warp".to_string(), "Scribe".to_string()]]
    );
}

#[tokio::test]
async fn session_config_and_factories_come_from_settings() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_home(dir.path());
    let settings = Settings {
        model: "scribe_v2_realtime".to_string(),
        reconnect_context: false,
        max_session_secs: 120,
        ..Settings::default()
    };

    let mut config = SessionConfig::from_settings(&settings, &paths);
    assert_eq!(config.model, "scribe_v2_realtime");
    assert!(!config.reconnect_context);
    assert_eq!(config.recordings_dir, paths.recordings_dir);
    assert_eq!(config.heartbeat, Duration::from_secs(2));
    assert!(
        config
            .cue_player
            .as_ref()
            .is_some_and(|player| player.enabled()),
        "from_settings installs a cue player following tones"
    );
    let tones_off = Settings {
        tones: false,
        ..Settings::default()
    };
    config.apply_settings(&tones_off);
    assert!(!config.cue_player.as_ref().unwrap().enabled());
    config.apply_settings(&settings);
    assert!(config.cue_player.as_ref().unwrap().enabled());
    let recordings_before = config.recordings_dir.clone();
    let next = Settings {
        model: "scribe_v3_live".to_string(),
        reconnect_context: true,
        ..Settings::default()
    };
    config.apply_settings(&next);
    assert_eq!(config.model, "scribe_v3_live");
    assert!(config.reconnect_context);
    assert_eq!(config.recordings_dir, recordings_before);
    assert_eq!(config.heartbeat, Duration::from_secs(2));

    let batch = Settings {
        dictation_mode: DictationMode::Batch,
        ..Settings::default()
    };
    let batch_config = SessionConfig::from_settings(&batch, &paths);
    assert_eq!(batch_config.mode, DictationMode::Batch);
    assert_eq!(batch_config.model, "scribe_v3");
    let mut batch_config = batch_config;
    batch_config.apply_settings(&next);
    assert_eq!(batch_config.mode, DictationMode::Live);
    assert_eq!(batch_config.model, "scribe_v3_live");
    assert_eq!(
        config.drain_timeout,
        warp_scribe_core::provider::DRAIN_TIMEOUT + warp_scribe_core::session::DRAIN_GRACE
    );

    // The local Whisper engine's CPU inference needs a longer stop drain than
    // the cloud path, and an idle engine change swaps the bound both ways.
    let local = Settings {
        engine: Engine::Whisper,
        ..settings.clone()
    };
    let local_config = SessionConfig::from_settings(&local, &paths);
    assert_eq!(local_config.model, "whisper-medium");
    assert_eq!(
        local_config.drain_timeout,
        warp_scribe_core::session::LOCAL_DRAIN_TIMEOUT
    );
    assert!(
        local_config.drain_timeout
            > warp_scribe_core::provider::DRAIN_TIMEOUT + warp_scribe_core::session::DRAIN_GRACE,
        "local Whisper must not use the cloud-tuned stop drain"
    );
    config.apply_settings(&local);
    assert_eq!(
        config.drain_timeout,
        warp_scribe_core::session::LOCAL_DRAIN_TIMEOUT
    );
    config.apply_settings(&settings);
    assert_eq!(
        config.drain_timeout,
        warp_scribe_core::provider::DRAIN_TIMEOUT + warp_scribe_core::session::DRAIN_GRACE
    );

    let factory = PwRecordFactory::from_settings(&settings);
    assert_eq!(factory.max_session, Some(Duration::from_secs(120)));

    let mut connector = RealtimeConnector::scribe(&settings, None);
    assert_eq!(connector.options().model, "scribe_v2_realtime");
    connector.set_keyterms(&["Warp".to_string()]);
    assert_eq!(connector.options().keyterms, vec!["Warp"]);
}

#[test]
fn apply_settings_updates_the_session_and_forwards_to_every_hook() {
    let harness = harness(Options::default());
    let mut session = harness.session;
    let settings = Settings {
        model: "scribe_v2_realtime".to_string(),
        language: "tr".to_string(),
        commit: "manual".to_string(),
        vad_silence_threshold_secs: 1.0,
        keyterms: vec!["Warp".to_string(), "Scribe".to_string()],
        filter_background_audio: true,
        multilang_mode: true,
        keepalive_interval_ms: 500,
        reconnect_context: false,
        inject: InjectMode::Deferred,
        live_preedit: false,
        hold_live: false,
        clipboard: ClipboardMode::Restore,
        paste_settle_ms: 42,
        max_session_secs: 123,
        history_retention_days: 7,
        history_retention_entries: 50,
        ..Settings::default()
    };

    session.apply_settings(&settings);

    assert_eq!(session.status().model, "scribe_v2_realtime");
    assert_eq!(
        harness.factory_applied.lock().unwrap().last(),
        Some(&settings)
    );
    assert_eq!(
        harness.connector_applied.lock().unwrap().last(),
        Some(&settings)
    );
    assert_eq!(
        harness.injector.applied.lock().unwrap().last(),
        Some(&settings)
    );
    assert_eq!(
        harness.effects.applied.lock().unwrap().last(),
        Some(&settings)
    );
}

#[tokio::test]
async fn production_capture_and_connector_apply_settings_for_the_next_take() {
    let settings = Settings {
        model: "scribe_v2_realtime".to_string(),
        language: "tr".to_string(),
        commit: "manual".to_string(),
        vad_silence_threshold_secs: 1.0,
        keyterms: vec!["Warp".to_string(), "Scribe".to_string()],
        filter_background_audio: true,
        multilang_mode: true,
        keepalive_interval_ms: 500,
        max_session_secs: 123,
        ..Settings::default()
    };

    let mut connector = RealtimeConnector::scribe(&Settings::default(), None);
    Connector::apply_settings(&mut connector, &settings);
    let options = connector.options();
    assert_eq!(options.model, "scribe_v2_realtime");
    assert_eq!(options.language.as_deref(), Some("tr"));
    assert_eq!(options.commit, "manual");
    assert_eq!(options.vad_silence_threshold_secs, 1.0);
    assert_eq!(options.keyterms, vec!["Warp", "Scribe"]);
    assert!(options.filter_background_audio);
    assert!(options.multilang_mode);
    assert_eq!(options.keepalive_interval_ms, 500);

    // The provider/key survived the settings swap: a missing key is still the
    // same readable connect error (no network touched).
    let mut without_key = RealtimeConnector::scribe(&Settings::default(), None);
    Connector::apply_settings(&mut without_key, &settings);
    let error = match without_key.connect().await {
        Ok(_) => panic!("a connector without a key cannot connect"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("no ElevenLabs API key"),
        "{error}"
    );

    let mut factory = PwRecordFactory::from_settings(&Settings::default());
    assert_eq!(factory.max_session, Some(Duration::from_secs(600)));
    SourceFactory::apply_settings(&mut factory, &settings);
    assert_eq!(factory.max_session, Some(Duration::from_secs(123)));
}

#[tokio::test]
async fn last_outcome_reports_copied_after_stop() {
    let harness = harness(Options::default());
    let injector = harness.injector.clone();
    let events = harness.events.clone();
    let chunks = harness.chunks.clone();
    let mut session = harness.session;
    assert_eq!(session.last_outcome(), None);
    send_event(
        &events,
        TranscriptEvent::SessionStarted {
            session_id: "s-1".to_string(),
        },
    );
    session.start(DictationVerb::Toggle).await.unwrap();
    push_chunk(&chunks, 1);
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    send_event(&events, TranscriptEvent::Committed("merhaba".to_string()));
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    *injector.stop_outcome.lock().unwrap() = Some(StopOutcome::Copied);
    session.stop().await.unwrap();
    assert_eq!(session.last_outcome(), Some(StopOutcome::Copied));
    assert_eq!(session.status().phase, Phase::Idle);

    // A subsequent start resets the outcome before its own attempt (this
    // harness has only one source, so that attempt fails before connecting).
    assert!(session.start(DictationVerb::Toggle).await.is_err());
    assert_eq!(session.last_outcome(), None);
}

#[tokio::test]
async fn last_outcome_reports_committed_after_stop() {
    let harness = harness(Options::default());
    let events = harness.events.clone();
    let chunks = harness.chunks.clone();
    let mut session = harness.session;
    send_event(
        &events,
        TranscriptEvent::SessionStarted {
            session_id: "s-1".to_string(),
        },
    );
    session.start(DictationVerb::Toggle).await.unwrap();
    push_chunk(&chunks, 1);
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    send_event(&events, TranscriptEvent::Committed("merhaba".to_string()));
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    session.stop().await.unwrap();
    assert_eq!(session.last_outcome(), Some(StopOutcome::Committed));
}

#[tokio::test]
async fn last_outcome_is_none_after_failure_and_cancel() {
    let harness1 = harness(Options::default());
    let events = harness1.events.clone();
    let chunks = harness1.chunks.clone();
    let mut session = harness1.session;
    send_event(
        &events,
        TranscriptEvent::SessionStarted {
            session_id: "s-1".to_string(),
        },
    );
    session.start(DictationVerb::Toggle).await.unwrap();
    push_chunk(&chunks, 1);
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    events
        .send(Err(ProviderError::Server(ServerError::new(
            "quota_exceeded",
        ))))
        .unwrap();
    assert!(session.pump().await.is_err());
    assert_eq!(session.last_outcome(), None);
    assert_eq!(session.phase(), Phase::Error);

    let harness2 = harness(Options::default());
    let events2 = harness2.events.clone();
    let chunks2 = harness2.chunks.clone();
    let mut session2 = harness2.session;
    send_event(
        &events2,
        TranscriptEvent::SessionStarted {
            session_id: "s-2".to_string(),
        },
    );
    session2.start(DictationVerb::Toggle).await.unwrap();
    push_chunk(&chunks2, 1);
    assert_eq!(session2.pump().await.unwrap(), Pump::Continue);
    session2.cancel().await;
    assert_eq!(session2.last_outcome(), None);
    assert_eq!(session2.phase(), Phase::Idle);
}

#[tokio::test]
async fn retry_last_uses_the_connector_and_injector_seams_once() {
    let harness = harness(Options::default());
    let mut session = harness.session;
    let recordings = harness._recordings.path().join("recordings");
    std::fs::create_dir_all(&recordings).unwrap();
    let mut spool = Spool::create(&recordings).unwrap();
    spool.write(&chunk(4)).unwrap();
    let take = spool.finish().unwrap();

    let result = session.retry_last().await;
    assert_eq!(result.action, RetryAction::Pasted);
    assert_eq!(result.text, "retry metni");
    assert_eq!(result.model.as_deref(), Some("scribe_v3"));
    assert_eq!(result.take.as_deref(), Some(take.as_path()));
    assert!(!take.exists(), "successful retry deletes the WAV");
    assert_eq!(
        fs::read(take.with_extension("txt")).unwrap(),
        b"",
        "the finished marker is empty/metadata-only"
    );
    assert_eq!(
        *harness.injector.deliveries.lock().unwrap(),
        vec!["retry metni"]
    );
    assert_eq!(session.last_outcome(), None);

    let second = session.retry_last().await;
    assert_eq!(second.action, RetryAction::NoTake);
    assert_eq!(
        harness.injector.deliveries.lock().unwrap().len(),
        1,
        "a second retry must not deliver again"
    );
}

#[tokio::test]
async fn failed_take_preserves_spool_until_retry_then_clears_after_success() {
    let harness = harness(Options::default());
    let events = harness.events.clone();
    let chunks = harness.chunks.clone();
    let mut session = harness.session;
    send_event(
        &events,
        TranscriptEvent::SessionStarted {
            session_id: "s-1".to_string(),
        },
    );
    session.start(DictationVerb::Toggle).await.unwrap();
    push_chunk(&chunks, 1);
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    events
        .send(Err(ProviderError::Server(ServerError::new(
            "quota_exceeded",
        ))))
        .unwrap();
    assert!(session.pump().await.is_err());
    let spool = session
        .status()
        .spool
        .clone()
        .expect("failed take keeps its spool path");
    assert!(spool.exists());

    let result = session.retry_last().await;
    assert_eq!(result.action, RetryAction::Pasted);
    assert!(!spool.exists());
    assert_eq!(
        session.status().spool,
        None,
        "a successful retry clears the stale Snapshot.spool"
    );
}

#[tokio::test]
async fn empty_retry_clears_the_stale_spool_snapshot() {
    let harness = harness(Options {
        batch_text: Some("   ".to_string()),
        ..Options::default()
    });
    let events = harness.events.clone();
    let chunks = harness.chunks.clone();
    let mut session = harness.session;
    send_event(
        &events,
        TranscriptEvent::SessionStarted {
            session_id: "s-1".to_string(),
        },
    );
    session.start(DictationVerb::Toggle).await.unwrap();
    push_chunk(&chunks, 1);
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    events
        .send(Err(ProviderError::Server(ServerError::new(
            "quota_exceeded",
        ))))
        .unwrap();
    assert!(session.pump().await.is_err());
    let spool = session.status().spool.clone().unwrap();
    assert!(spool.exists());

    let result = session.retry_last().await;
    assert_eq!(result.action, RetryAction::NoSpeech);
    assert!(!spool.exists());
    assert_eq!(
        session.status().spool,
        None,
        "an empty retry clears the stale Snapshot.spool"
    );
}

#[tokio::test]
async fn retry_last_keeps_the_take_when_recovered_delivery_fails() {
    let harness = harness(Options {
        delivery_fails: true,
        ..Options::default()
    });
    let mut session = harness.session;
    let recordings = harness._recordings.path().join("recordings");
    std::fs::create_dir_all(&recordings).unwrap();
    let mut spool = Spool::create(&recordings).unwrap();
    spool.write(&chunk(4)).unwrap();
    let take = spool.finish().unwrap();

    let failed = session.retry_last().await;
    assert_eq!(failed.action, RetryAction::Failed);
    assert!(take.exists());
    assert_eq!(fs::read(take.with_extension("txt")).unwrap(), b"");
    assert!(
        failed
            .error
            .as_deref()
            .unwrap()
            .contains("the transcript is recorded in history when history is enabled")
    );
    let second = session.retry_last().await;
    assert_eq!(second.action, RetryAction::NoTake);
    assert_eq!(
        harness.injector.deliveries.lock().unwrap().len(),
        1,
        "the finished marker prevents a second delivery attempt"
    );
}

#[tokio::test]
async fn retry_last_copies_when_direct_delivery_is_unavailable() {
    let harness = harness(Options::default());
    let mut session = harness.session;
    *harness.injector.delivery.lock().unwrap() = Some(StopOutcome::Copied);
    let recordings = harness._recordings.path().join("recordings");
    std::fs::create_dir_all(&recordings).unwrap();
    let mut spool = Spool::create(&recordings).unwrap();
    spool.write(&chunk(4)).unwrap();
    let take = spool.finish().unwrap();
    let result = session.retry_last().await;
    assert_eq!(result.action, RetryAction::Copied);
    assert!(!take.exists());
    assert_eq!(harness.injector.deliveries.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn start_cue_plays_at_listening_before_the_provider_connect() {
    let harness = harness(Options {
        connect_delay: Duration::from_millis(200),
        ..Options::default()
    });
    let events = harness.events.clone();
    let (player, mut cues) = tone_player(harness._recordings.path(), true);
    let mut session = harness.session;
    session.set_tone_player(player);
    send_event(
        &events,
        TranscriptEvent::SessionStarted {
            session_id: "s-1".to_string(),
        },
    );
    let mut start = Box::pin(session.start(DictationVerb::Toggle));
    let cue = tokio::select! {
        cue = tokio::time::timeout(Duration::from_millis(100), cues.recv()) => {
            cue.expect("start cue must play before the provider connect completes")
                .unwrap()
        }
        result = &mut start => panic!("start finished before the start cue: {result:?}"),
    };
    assert_eq!(cue, "start.wav");
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut start)
            .await
            .is_err(),
        "the provider connect must still be pending when the cue plays"
    );
    tokio::time::timeout(Duration::from_millis(800), start)
        .await
        .unwrap()
        .unwrap();
    assert!(cues.try_recv().is_err(), "the start cue must not repeat");
}

#[tokio::test]
async fn stop_cue_precedes_a_blocked_drain_and_error_cue_follows_failure() {
    let harness = harness(Options {
        drain_hang: true,
        drain_timeout: Duration::from_millis(160),
        ..Options::default()
    });
    let events = harness.events.clone();
    let chunks = harness.chunks.clone();
    let (player, mut cues) = tone_player(harness._recordings.path(), true);
    let mut session = harness.session;
    session.set_tone_player(player);
    send_event(
        &events,
        TranscriptEvent::SessionStarted {
            session_id: "s-1".to_string(),
        },
    );
    session.start(DictationVerb::Toggle).await.unwrap();
    assert_eq!(cues.recv().await.unwrap(), "start.wav");
    push_chunk(&chunks, 1);
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);

    let mut stop = Box::pin(session.stop());
    let stop_cue = tokio::select! {
        cue = tokio::time::timeout(Duration::from_millis(80), cues.recv()) => {
            cue.expect("stop cue must play when Finalising begins, before the blocked drain")
                .unwrap()
        }
        result = &mut stop => panic!("stop finished before the stop cue: {result:?}"),
    };
    assert_eq!(stop_cue, "stop.wav");
    let error = tokio::time::timeout(Duration::from_secs(1), stop)
        .await
        .unwrap()
        .unwrap_err();
    assert!(matches!(error, SessionError::DrainTimeout(_)), "{error:?}");
    assert_eq!(
        cues.recv().await.unwrap(),
        "error.wav",
        "a failed drain plays the error cue after the stop cue"
    );
    assert!(cues.try_recv().is_err(), "no duplicate error cue");
}

#[tokio::test]
async fn natural_source_end_plays_stop_once_and_connect_failure_plays_error() {
    let harness1 = harness(Options::default());
    let events = harness1.events.clone();
    let chunks = harness1.chunks.clone();
    let (player, mut cues) = tone_player(harness1._recordings.path(), true);
    let mut session = harness1.session;
    session.set_tone_player(player);
    send_event(
        &events,
        TranscriptEvent::SessionStarted {
            session_id: "s-1".to_string(),
        },
    );
    session.start(DictationVerb::Toggle).await.unwrap();
    assert_eq!(cues.recv().await.unwrap(), "start.wav");
    chunks.send(Ok(None)).unwrap();
    assert_eq!(session.pump().await.unwrap(), Pump::SourceEnded);
    session.stop_capture().await.unwrap();
    assert_eq!(
        cues.recv().await.unwrap(),
        "stop.wav",
        "natural source end enters Finalising and plays the stop cue"
    );
    while session.phase() == Phase::Finalising {
        session.pump().await.unwrap();
    }
    assert!(cues.try_recv().is_err(), "the stop cue must not repeat");

    let harness2 = harness(Options {
        fail_connect: true,
        ..Options::default()
    });
    let events = harness2.events.clone();
    let (player, mut cues) = tone_player(harness2._recordings.path(), true);
    let mut session = harness2.session;
    session.set_tone_player(player);
    send_event(
        &events,
        TranscriptEvent::SessionStarted {
            session_id: "s-2".to_string(),
        },
    );
    assert!(session.start(DictationVerb::Toggle).await.is_err());
    assert_eq!(cues.recv().await.unwrap(), "start.wav");
    assert_eq!(cues.recv().await.unwrap(), "error.wav");
    assert!(cues.try_recv().is_err());
}

#[tokio::test]
async fn tones_false_silences_cues_and_live_apply_settings_toggles_them() {
    let harness = harness(Options::default());
    let events = harness.events.clone();
    let chunks = harness.chunks.clone();
    let (player, mut cues) = tone_player(harness._recordings.path(), false);
    let probe = player.clone();
    let mut session = harness.session;
    session.set_tone_player(player);
    send_event(
        &events,
        TranscriptEvent::SessionStarted {
            session_id: "s-1".to_string(),
        },
    );
    session.start(DictationVerb::Toggle).await.unwrap();
    push_chunk(&chunks, 1);
    assert_eq!(session.pump().await.unwrap(), Pump::Continue);
    session.stop().await.unwrap();
    assert!(cues.try_recv().is_err(), "tones=false must silence cues");

    let on = Settings {
        tones: true,
        ..Settings::default()
    };
    session.apply_settings(&on);
    assert!(
        probe.enabled(),
        "settings_set tones=true enables the cue player"
    );
    let off = Settings {
        tones: false,
        ..Settings::default()
    };
    session.apply_settings(&off);
    assert!(
        !probe.enabled(),
        "settings_set tones=false disables cues live"
    );
}

// ---------------------------------------------------------------------------
// Failure semantics (ported from old session_failures.rs)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_connect_failure_keeps_the_spool_and_sets_error() {
    let harness = harness(Options {
        connect_delay: Duration::from_millis(20),
        fail_connect: true,
        ..Options::default()
    });
    push_chunk(&harness.chunks, 1);

    let mut session = harness.session;
    let error = session.start(DictationVerb::Toggle).await.unwrap_err();
    assert!(error.to_string().contains("no network"));
    let snapshot = session.status();
    assert_eq!(snapshot.phase, Phase::Error);
    assert!(snapshot.last_error.unwrap().contains("no network"));
    assert!(snapshot.spool.unwrap().exists());
    assert!(harness.injector.calls().contains(&"abort".to_string()));
    assert!(
        harness
            .effects
            .calls()
            .iter()
            .any(|call| call.starts_with("error:"))
    );
}

#[tokio::test]
async fn a_server_error_sets_error_keeps_the_spool_and_aborts_injection() {
    let harness = harness(Options::default());
    started(&harness);
    harness
        .events
        .send(Err(ProviderError::Server(ServerError::new(
            "quota_exceeded",
        ))))
        .unwrap();

    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    let spool = session.status().spool.unwrap();
    let error = session.pump().await.unwrap_err();

    assert!(error.to_string().contains("quota"));
    assert_eq!(session.phase(), Phase::Error);
    assert!(session.status().last_error.unwrap().contains("quota"));
    assert!(spool.exists());
    assert!(harness.injector.calls().contains(&"abort".to_string()));
    assert!(
        harness
            .effects
            .calls()
            .iter()
            .any(|call| call.starts_with("error:"))
    );
}

#[tokio::test]
async fn a_microphone_failure_before_connect_keeps_the_spool() {
    let harness = harness(Options {
        open_error: Some(AudioError::Exited("no target node".to_string())),
        ..Options::default()
    });
    let mut session = harness.session;
    let error = session.start(DictationVerb::Toggle).await.unwrap_err();
    assert!(error.to_string().contains("no target node"));
    assert_eq!(session.phase(), Phase::Error);
    assert!(session.status().spool.unwrap().exists());
    assert!(harness.injector.calls().contains(&"abort".to_string()));
}

#[tokio::test]
async fn a_microphone_failure_mid_session_keeps_the_spool() {
    let harness = harness(Options::default());
    started(&harness);
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    let spool = session.status().spool.unwrap();
    harness
        .chunks
        .send(Err(AudioError::Exited("pipe broke".to_string())))
        .unwrap();

    assert!(session.pump().await.is_err());
    assert_eq!(session.phase(), Phase::Error);
    assert!(spool.exists());
}

#[tokio::test]
async fn an_empty_session_deletes_the_spool_and_says_no_speech() {
    let harness = harness(Options::default());
    started(&harness);
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    let spool = session.status().spool.unwrap();

    let snapshot = session.stop().await.unwrap();
    assert_eq!(snapshot.phase, Phase::Idle);
    assert!(snapshot.last_transcript.is_none());
    assert!(snapshot.spool.is_none());
    assert!(!spool.exists());
    assert!(harness.effects.calls().contains(&"no_speech".to_string()));
    assert!(harness.effects.histories().is_empty());
}

#[tokio::test]
async fn a_commit_failure_aborts_without_panicking() {
    let harness = harness(Options {
        fail_commit: true,
        ..Options::default()
    });
    started(&harness);
    send_event(
        &harness.events,
        TranscriptEvent::Committed("metin".to_string()),
    );

    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    let spool = session.status().spool.unwrap();
    assert!(session.pump().await.is_err());
    assert_eq!(session.phase(), Phase::Error);
    assert!(spool.exists());
    assert!(harness.injector.calls().contains(&"abort".to_string()));
}

#[tokio::test]
async fn auth_quota_and_rate_errors_all_end_in_error_with_the_spool() {
    for code in ["auth_error", "quota_exceeded", "rate_limited"] {
        let harness = harness(Options::default());
        started(&harness);
        harness
            .events
            .send(Err(ProviderError::Server(ServerError::new(code))))
            .unwrap();

        let mut session = harness.session;
        session.start(DictationVerb::Toggle).await.unwrap();
        let spool = session.status().spool.unwrap();
        let error = session.pump().await.unwrap_err();
        assert!(error.to_string().len() > 10, "no sentence for {code}");
        assert_eq!(session.phase(), Phase::Error, "wrong phase for {code}");
        assert!(spool.exists(), "spool deleted for {code}");
    }
}

#[tokio::test]
async fn a_source_that_ends_cleanly_stops_and_reports_no_speech() {
    let harness = harness(Options::default());
    started(&harness);
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    let spool = session.status().spool.unwrap();
    harness.chunks.send(Ok(None)).unwrap();

    assert_eq!(session.pump().await.unwrap(), Pump::SourceEnded);
    session.stop_capture().await.unwrap();
    while session.phase() == Phase::Finalising {
        session.pump().await.unwrap();
    }
    assert_eq!(session.phase(), Phase::Idle);
    assert!(!spool.exists());
    assert!(harness.effects.calls().contains(&"no_speech".to_string()));
    assert!(harness.effects.histories().is_empty());
}

#[tokio::test]
async fn stopping_while_connecting_drops_the_start_future_cleanly() {
    let harness = harness(Options {
        connect_delay: Duration::from_secs(10),
        ..Options::default()
    });
    let mut session = harness.session;

    {
        let start = session.start(DictationVerb::Toggle);
        tokio::pin!(start);
        tokio::select! {
            result = &mut start => panic!("start finished unexpectedly: {result:?}"),
            _ = tokio::time::sleep(Duration::from_millis(20)) => {}
        }
    }

    session.abort_connecting().await;
    assert_eq!(session.phase(), Phase::Idle);
    assert!(harness.injector.calls().contains(&"abort".to_string()));
    assert!(session.status().spool.unwrap().exists());
}

#[tokio::test]
async fn a_failed_reconnect_keeps_the_spool_and_sets_error() {
    let harness = harness(Options {
        reconnect_fail: true,
        ..Options::default()
    });
    started(&harness);
    let mut session = harness.session;
    session.start(DictationVerb::Toggle).await.unwrap();
    let spool = session.status().spool.unwrap();
    drop(harness.events);

    let error = session.pump().await.unwrap_err();
    assert!(error.to_string().contains("does not reconnect"), "{error}");
    assert_eq!(session.phase(), Phase::Error);
    assert!(spool.exists());
    assert!(harness.injector.calls().contains(&"abort".to_string()));
}

#[tokio::test]
async fn a_missing_key_is_a_readable_connect_error() {
    let mut connector = RealtimeConnector::scribe(&Settings::default(), None);
    let error = match connector.connect().await {
        Ok(_) => panic!("expected a missing key"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("no ElevenLabs API key"),
        "{error}"
    );
}

// ---------------------------------------------------------------------------
// Scripted process smoke tests (no real pw-record, no microphone)
// ---------------------------------------------------------------------------

#[cfg(unix)]
mod scripted_process {
    use super::*;

    struct ProcessFactory {
        program: PathBuf,
        pid_file: PathBuf,
        max_session: Option<Duration>,
    }

    impl SourceFactory for ProcessFactory {
        type Source = PwRecord;

        fn open(&mut self) -> Result<Self::Source, AudioError> {
            let mut command = tokio::process::Command::new(&self.program);
            command.env("PIDFILE", &self.pid_file);
            PwRecord::from_command(command, self.max_session)
        }
    }

    fn process_factory(
        dir: &std::path::Path,
        script_body: &str,
        max_session: Option<Duration>,
    ) -> (ProcessFactory, PathBuf) {
        let program = dir.join("pw-record");
        fs::write(&program, format!("#!/bin/sh\n{script_body}\n")).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let pid_file = dir.join("pw-record.pid");
        (
            ProcessFactory {
                program,
                pid_file: pid_file.clone(),
                max_session,
            },
            pid_file,
        )
    }

    fn read_pid(pid_file: &std::path::Path) -> u32 {
        fs::read_to_string(pid_file)
            .unwrap_or_default()
            .trim()
            .parse()
            .unwrap_or(0)
    }

    async fn wait_for_pid(pid_file: &std::path::Path) -> u32 {
        for _ in 0..200 {
            let pid = read_pid(pid_file);
            if pid > 0 {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the scripted pw-record did not write its pid file");
    }

    async fn wait_for_gone(pid: u32) {
        for _ in 0..200 {
            if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("scripted pw-record child {pid} is still alive (orphan)");
    }

    struct ProcessHarness {
        session: Session<ProcessFactory, FakeConnector, FakeInjector, FakeEffects>,
        events: mpsc::UnboundedSender<Event>,
        effects: FakeEffects,
        _recordings: tempfile::TempDir,
    }

    fn process_harness(max_session: Option<Duration>) -> (ProcessHarness, PathBuf) {
        let recordings = tempfile::TempDir::new().unwrap();
        let (factory, pid_file) = process_factory(
            recordings.path(),
            "echo $$ > \"$PIDFILE\"; exec sleep 30",
            max_session,
        );
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let sent = Arc::new(Mutex::new(Vec::new()));
        let keyterms = Arc::new(Mutex::new(Vec::new()));
        let client = FakeClient {
            events: event_rx,
            sent,
            keyterms,
            drained: Vec::new(),
            drain_hang: false,
            drain_started: None,
        };
        let effects = FakeEffects::default();
        let session = Session::new(
            factory,
            FakeConnector {
                client: Some(client),
                reconnect_clients: VecDeque::new(),
                reconnects: Arc::new(Mutex::new(Vec::new())),
                connect_calls: Arc::new(Mutex::new(0)),
                batch_calls: Arc::new(Mutex::new(Vec::new())),
                batch_fail: false,
                batch_hang: false,
                delay: Duration::ZERO,
                reconnect_delay: Duration::ZERO,
                fail: false,
                reconnect_fail: false,
                reconnect_started: None,
                applied: Arc::new(Mutex::new(Vec::new())),
                batch_text: "retry metni".to_string(),
            },
            FakeInjector::default(),
            effects.clone(),
            SessionConfig {
                model: "scribe_v3_live".to_string(),
                mode: DictationMode::Live,
                reconnect_context: true,
                recordings_dir: recordings.path().join("recordings"),
                heartbeat: Duration::from_secs(60),
                drain_timeout: Duration::from_secs(4),
                cue_player: None,
            },
        );
        (
            ProcessHarness {
                session,
                events: event_tx,
                effects,
                _recordings: recordings,
            },
            pid_file,
        )
    }

    #[tokio::test]
    async fn a_scripted_capture_failure_leaves_no_orphan_pw_record_child() {
        let (mut harness, pid_file) = process_harness(None);
        harness
            .events
            .send(Ok(TranscriptEvent::SessionStarted {
                session_id: "s-1".to_string(),
            }))
            .unwrap();
        harness.session.start(DictationVerb::Toggle).await.unwrap();
        let spool = harness.session.status().spool.unwrap();
        let pid = wait_for_pid(&pid_file).await;
        assert!(std::path::Path::new(&format!("/proc/{pid}")).exists());

        harness
            .events
            .send(Err(ProviderError::Server(ServerError::new(
                "quota_exceeded",
            ))))
            .unwrap();
        assert!(harness.session.pump().await.is_err());
        assert_eq!(harness.session.phase(), Phase::Error);
        assert!(spool.exists(), "the failed take keeps its WAV for retry");
        wait_for_gone(pid).await;
    }

    #[tokio::test]
    async fn a_max_session_take_stops_cleanly_without_an_orphan_or_error() {
        let (mut harness, pid_file) = process_harness(Some(Duration::from_millis(50)));
        harness
            .events
            .send(Ok(TranscriptEvent::SessionStarted {
                session_id: "s-1".to_string(),
            }))
            .unwrap();
        harness.session.start(DictationVerb::Toggle).await.unwrap();
        let spool = harness.session.status().spool.unwrap();
        let pid = wait_for_pid(&pid_file).await;
        tokio::time::sleep(Duration::from_millis(80)).await;

        assert_eq!(harness.session.pump().await.unwrap(), Pump::SourceEnded);
        harness.session.stop().await.unwrap();
        assert_eq!(harness.session.phase(), Phase::Idle);
        assert!(harness.session.status().last_error.is_none());
        assert!(harness.session.status().spool.is_none());
        assert!(!spool.exists());
        assert!(harness.effects.calls().contains(&"no_speech".to_string()));
        wait_for_gone(pid).await;
    }
}
