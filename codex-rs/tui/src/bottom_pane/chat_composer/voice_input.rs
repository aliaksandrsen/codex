use super::ChatComposer;
use super::InputResult;
use crate::app_event::AppEvent;
use crate::app_event_sender::AppEventSender;
use crate::tui::FrameRequester;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU16;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;
use std::time::Instant;
use tokio::runtime::Handle;

#[derive(Default)]
pub(super) struct VoiceState {
    pub(super) space_hold_started_at: Option<Instant>,
    pub(super) space_hold_element_id: Option<String>,
    pub(super) space_hold_trigger: Option<Arc<AtomicBool>>,
    pub(super) key_release_supported: bool,
    pub(super) space_hold_repeat_seen: bool,
    pub(super) voice: Option<crate::voice::VoiceCapture>,
    pub(super) recording_placeholder_id: Option<String>,
    pub(super) space_recording_started_at: Option<Instant>,
    pub(super) space_recording_last_repeat_at: Option<Instant>,
}

impl VoiceState {
    pub(super) fn new(key_release_supported: bool) -> Self {
        Self {
            key_release_supported,
            ..Default::default()
        }
    }
}

impl ChatComposer {
    pub(super) fn handle_voice_space_key_event(
        &mut self,
        key_event: &KeyEvent,
    ) -> Option<(InputResult, bool)> {
        if !matches!(key_event.code, KeyCode::Char(' ')) {
            return None;
        }
        match key_event.kind {
            KeyEventKind::Press => {
                if self.draft.paste_burst.is_active() {
                    return None;
                }

                if self.current_text().is_empty() {
                    if self.start_recording_with_placeholder() {
                        return Some((InputResult::None, true));
                    }
                    return None;
                }
                if !self.voice_state.key_release_supported {
                    return None;
                }

                if self.voice_state.space_hold_started_at.is_some() {
                    if !self.voice_state.key_release_supported {
                        self.voice_state.space_hold_repeat_seen = true;
                    }
                    return Some((InputResult::None, false));
                }

                let elem_id = self.next_id();
                self.draft
                    .textarea
                    .insert_named_element(" ", elem_id.clone());
                self.voice_state.space_hold_started_at = Some(Instant::now());
                self.voice_state.space_hold_element_id = Some(elem_id);
                self.voice_state.space_hold_repeat_seen = false;

                let flag = Arc::new(AtomicBool::new(false));
                let frame = self.frame_requester.clone();
                schedule_space_hold_timer(Arc::clone(&flag), frame);
                self.voice_state.space_hold_trigger = Some(flag);

                Some((InputResult::None, true))
            }
            KeyEventKind::Repeat => {
                if self.voice_state.space_hold_started_at.is_some() {
                    if !self.voice_state.key_release_supported {
                        self.voice_state.space_hold_repeat_seen = true;
                    }
                    return Some((InputResult::None, false));
                }
                None
            }
            KeyEventKind::Release => {
                self.voice_state.space_hold_started_at = None;
                if let Some(id) = self.voice_state.space_hold_element_id.take() {
                    let _ = self.draft.textarea.replace_element_by_id(&id, " ");
                }
                self.sync_bash_mode_from_text();
                self.sync_popups();
                self.voice_state.space_hold_trigger = None;
                self.voice_state.space_hold_repeat_seen = false;
                Some((InputResult::None, true))
            }
        }
    }

    pub(super) fn handle_key_event_while_recording(
        &mut self,
        key_event: KeyEvent,
    ) -> Option<(InputResult, bool)> {
        if self.voice_state.voice.is_some() {
            let should_stop = if self.voice_state.key_release_supported {
                match key_event.kind {
                    KeyEventKind::Release => matches!(key_event.code, KeyCode::Char(' ')),
                    KeyEventKind::Press | KeyEventKind::Repeat => {
                        !matches!(key_event.code, KeyCode::Char(' '))
                    }
                }
            } else {
                match key_event.kind {
                    KeyEventKind::Release => matches!(key_event.code, KeyCode::Char(' ')),
                    KeyEventKind::Press | KeyEventKind::Repeat => {
                        if matches!(key_event.code, KeyCode::Char(' ')) {
                            self.voice_state.space_recording_last_repeat_at = Some(Instant::now());
                            false
                        } else {
                            true
                        }
                    }
                }
            };

            if should_stop {
                let needs_redraw = self.stop_recording_and_start_transcription();
                return Some((InputResult::None, needs_redraw));
            }

            return Some((InputResult::None, false));
        }

        None
    }

    pub(crate) fn process_space_hold_trigger(&mut self) {
        if let Some(flag) = self.voice_state.space_hold_trigger.as_ref()
            && flag.load(Ordering::Relaxed)
            && self.voice_state.space_hold_started_at.is_some()
            && self.voice_state.voice.is_none()
        {
            let _ = self.on_space_hold_timeout();
        }

        const SPACE_REPEAT_INITIAL_GRACE_MILLIS: u64 = 700;
        const SPACE_REPEAT_IDLE_TIMEOUT_MILLIS: u64 = 250;
        if !self.voice_state.key_release_supported && self.voice_state.voice.is_some() {
            let now = Instant::now();
            let initial_grace = Duration::from_millis(SPACE_REPEAT_INITIAL_GRACE_MILLIS);
            let repeat_idle_timeout = Duration::from_millis(SPACE_REPEAT_IDLE_TIMEOUT_MILLIS);
            if let Some(started_at) = self.voice_state.space_recording_started_at
                && now.saturating_duration_since(started_at) >= initial_grace
            {
                let should_stop = match self.voice_state.space_recording_last_repeat_at {
                    Some(last_repeat_at) => {
                        now.saturating_duration_since(last_repeat_at) >= repeat_idle_timeout
                    }
                    None => true,
                };
                if should_stop {
                    let _ = self.stop_recording_and_start_transcription();
                }
            }
        }
    }

    pub(crate) fn on_space_hold_timeout(&mut self) -> bool {
        if self.voice_state.voice.is_some() {
            return false;
        }
        if self.voice_state.space_hold_started_at.is_some() {
            if !self.voice_state.key_release_supported && !self.voice_state.space_hold_repeat_seen {
                if let Some(id) = self.voice_state.space_hold_element_id.take() {
                    let _ = self.draft.textarea.replace_element_by_id(&id, " ");
                }
                self.sync_bash_mode_from_text();
                self.sync_popups();
                self.voice_state.space_hold_started_at = None;
                self.voice_state.space_hold_trigger = None;
                self.voice_state.space_hold_repeat_seen = false;
                return true;
            }

            if let Some(id) = self.voice_state.space_hold_element_id.take() {
                let replacement = if self
                    .draft
                    .textarea
                    .named_element_range(&id)
                    .and_then(|range| {
                        self.draft.textarea.text()[..range.start]
                            .chars()
                            .next_back()
                    })
                    .is_some_and(|ch| ch == ' ')
                {
                    ""
                } else {
                    " "
                };
                let _ = self.draft.textarea.replace_element_by_id(&id, replacement);
                self.sync_bash_mode_from_text();
                self.sync_popups();
            }
            self.voice_state.space_hold_started_at = None;
            self.voice_state.space_hold_trigger = None;
            self.voice_state.space_hold_repeat_seen = false;

            self.start_recording_with_placeholder()
        } else {
            false
        }
    }

    fn stop_recording_and_start_transcription(&mut self) -> bool {
        let Some(vc) = self.voice_state.voice.take() else {
            return false;
        };
        self.voice_state.space_recording_started_at = None;
        self.voice_state.space_recording_last_repeat_at = None;
        match vc.finish_recording() {
            Ok(audio) => {
                let total_samples = audio.data.len() as f32;
                let samples_per_second = (audio.sample_rate as f32) * (audio.channels as f32);
                let duration_seconds = if samples_per_second > 0.0 {
                    total_samples / samples_per_second
                } else {
                    0.0
                };
                const MIN_DURATION_SECONDS: f32 = 1.0;
                if duration_seconds < MIN_DURATION_SECONDS {
                    if let Some(id) = self.voice_state.recording_placeholder_id.take() {
                        let _ = self.draft.textarea.replace_element_by_id(&id, "");
                    }
                    return true;
                }

                let id = match self.voice_state.recording_placeholder_id.take() {
                    Some(id) => id,
                    None => self.next_id(),
                };
                let placeholder_text = "⠋";
                let _ = self
                    .draft
                    .textarea
                    .update_named_element_by_id(&id, placeholder_text);
                let tx = self.app_event_tx.clone();
                crate::voice::transcribe_async(id, audio, tx);
                true
            }
            Err(error) => {
                tracing::error!("failed to stop voice capture: {error}");
                true
            }
        }
    }

    fn start_recording_with_placeholder(&mut self) -> bool {
        match crate::voice::VoiceCapture::start() {
            Ok(vc) => {
                self.voice_state.voice = Some(vc);
                if self.voice_state.key_release_supported {
                    self.voice_state.space_recording_started_at = None;
                } else {
                    self.voice_state.space_recording_started_at = Some(Instant::now());
                }
                self.voice_state.space_recording_last_repeat_at = None;
                let id = self.next_id();
                self.draft.textarea.insert_named_element("", id.clone());
                self.voice_state.recording_placeholder_id = Some(id.clone());
                if let Some(voice) = &self.voice_state.voice {
                    let peak = voice.last_peak_arc();
                    let stop = voice.stopped_flag();
                    self.spawn_recording_meter(id, peak, stop);
                }
                true
            }
            Err(error) => {
                self.voice_state.space_recording_started_at = None;
                self.voice_state.space_recording_last_repeat_at = None;
                tracing::error!("failed to start voice capture: {error}");
                false
            }
        }
    }

    fn spawn_recording_meter(&self, id: String, last_peak: Arc<AtomicU16>, stop: Arc<AtomicBool>) {
        let tx = self.app_event_tx.clone();
        let task = move || recording_meter_loop(tx, id, last_peak, stop);

        if let Ok(handle) = Handle::try_current() {
            handle.spawn_blocking(task);
        } else {
            thread::spawn(task);
        }
    }
}

fn recording_meter_loop(
    tx: AppEventSender,
    id: String,
    last_peak: Arc<AtomicU16>,
    stop: Arc<AtomicBool>,
) {
    let mut meter = crate::voice::RecordingMeterState::new();
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let text = meter.next_text(last_peak.load(Ordering::Relaxed));
        tx.send(AppEvent::UpdateRecordingMeter {
            id: id.clone(),
            text,
        });
        thread::sleep(Duration::from_millis(100));
    }
}

fn schedule_space_hold_timer(flag: Arc<AtomicBool>, frame: Option<FrameRequester>) {
    const HOLD_DELAY_MILLIS: u64 = 1_000;
    if let Ok(handle) = Handle::try_current() {
        handle.spawn(async move {
            tokio::time::sleep(Duration::from_millis(HOLD_DELAY_MILLIS)).await;
            complete_space_hold_timer(flag, frame);
        });
    } else {
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(HOLD_DELAY_MILLIS));
            complete_space_hold_timer(flag, frame);
        });
    }
}

fn complete_space_hold_timer(flag: Arc<AtomicBool>, frame: Option<FrameRequester>) {
    flag.store(true, Ordering::Relaxed);
    if let Some(frame) = frame {
        frame.schedule_frame();
    }
}
