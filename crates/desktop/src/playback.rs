//! Retained local and meeting audio playback with independent per-track controls.

use super::{
    Reader, button,
    text_entry::TextEntry,
    timestamp,
    workspace::{MediaIcon, media_action},
};
use crate::appearance::{colors, language};
use gpui::{Context, Entity, Role, div, prelude::*, px};
use rodio::cpal::{
    DeviceId,
    traits::{DeviceTrait, HostTrait},
};
use rodio::{
    Decoder, Player, Source,
    stream::{DeviceSinkBuilder, MixerDeviceSink},
};
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const SEEK_STEP: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TrackKind {
    Microphone,
    Meeting,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct TrackSettings {
    pub muted: bool,
    pub volume: f32,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PlaybackSettings {
    pub microphone: TrackSettings,
    pub meeting: TrackSettings,
}

impl Default for PlaybackSettings {
    fn default() -> Self {
        Self {
            microphone: TrackSettings {
                muted: false,
                volume: 1.0,
            },
            meeting: TrackSettings {
                muted: false,
                volume: 1.0,
            },
        }
    }
}

impl PlaybackSettings {
    fn get(&self, kind: TrackKind) -> TrackSettings {
        match kind {
            TrackKind::Microphone => self.microphone,
            TrackKind::Meeting => self.meeting,
        }
    }

    fn get_mut(&mut self, kind: TrackKind) -> &mut TrackSettings {
        match kind {
            TrackKind::Microphone => &mut self.microphone,
            TrackKind::Meeting => &mut self.meeting,
        }
    }
}

struct Track {
    kind: TrackKind,
    player: Player,
}

/// A synchronized set of retained tracks. Seeking rebuilds the players so a track that ended
/// before a requested time can be silent in the gap and can still be heard after seeking back.
pub(super) struct Playback {
    tracks: Vec<Track>,
    files: Vec<PathBuf>,
    _stream: MixerDeviceSink,
    disconnected: Arc<AtomicBool>,
    output: Option<DeviceId>,
    sample: Option<SpeakerSample>,
    position: Duration,
    started_at: Option<Instant>,
    duration: Duration,
}

struct SpeakerSample {
    cluster: String,
    player: Player,
}

pub(super) struct PlaybackView<'a> {
    pub playback: Option<&'a Playback>,
    pub files: &'a [PathBuf],
    pub settings: PlaybackSettings,
    pub follow: bool,
    pub selected_ms: u64,
    pub fallback_duration_ms: u64,
    pub seek_input: &'a Entity<TextEntry>,
}

impl Playback {
    pub fn open(
        files: &[PathBuf],
        fallback_duration: Duration,
        at: Duration,
        play: bool,
        settings: PlaybackSettings,
    ) -> io::Result<Self> {
        Self::open_on(files, fallback_duration, at, play, settings, None)
    }

    fn open_on(
        files: &[PathBuf],
        fallback_duration: Duration,
        at: Duration,
        play: bool,
        settings: PlaybackSettings,
        output: Option<DeviceId>,
    ) -> io::Result<Self> {
        // Bluetooth outputs can reject Rodio's fixed 50 ms buffer. Negotiate the
        // native buffer first and never silently replay private audio on another device.
        let disconnected = Arc::new(AtomicBool::new(false));
        let flag = disconnected.clone();
        let builder = match &output {
            None => DeviceSinkBuilder::from_default_device(),
            Some(id) => DeviceSinkBuilder::from_device(
                rodio::cpal::default_host()
                    .device_by_id(id)
                    .ok_or_else(|| io::Error::other("Output disconnected"))?,
            ),
        };
        let mut stream = builder
            .and_then(|builder| {
                builder
                    .with_buffer_size(rodio::cpal::BufferSize::Default)
                    .with_error_callback(move |_| flag.store(true, Ordering::Release))
                    .open_sink_or_fallback()
            })
            .map_err(|error| {
                io::Error::other(
                    std::error::Error::source(&error)
                        .map_or_else(|| error.to_string(), ToString::to_string),
                )
            })?;
        stream.log_on_drop(false);
        let (tracks, duration) = build_tracks(files, &stream, at, fallback_duration, settings)?;
        let position = at.min(duration);
        let playing = play && position < duration;
        if playing {
            for track in &tracks {
                track.player.play();
            }
        }
        Ok(Self {
            tracks,
            files: files.to_vec(),
            _stream: stream,
            disconnected,
            output,
            sample: None,
            position,
            started_at: playing.then(Instant::now),
            duration,
        })
    }

    pub fn position(&self) -> Duration {
        let elapsed = self
            .started_at
            .map_or(Duration::ZERO, |started| started.elapsed());
        self.position.saturating_add(elapsed).min(self.duration)
    }

    pub fn duration(&self) -> Duration {
        self.duration
    }

    pub fn is_playing(&self) -> bool {
        self.started_at.is_some()
    }

    pub fn finished(&self) -> bool {
        self.is_playing() && self.position() >= self.duration
    }

    pub(super) fn output_device(&self) -> Option<DeviceId> {
        self.output.clone()
    }

    pub fn output_lost(&self) -> bool {
        self.disconnected.load(Ordering::Acquire)
    }

    pub fn toggle(&mut self, settings: PlaybackSettings) -> io::Result<()> {
        if self.output_lost() {
            *self = Self::open_on(
                &self.files,
                self.duration,
                self.position(),
                true,
                settings,
                self.output.clone(),
            )?;
            return Ok(());
        }
        self.stop_speaker_sample();
        if self.is_playing() {
            self.pause();
            return Ok(());
        }
        if self.position() >= self.duration {
            self.seek(Duration::ZERO, settings)?;
        }
        for track in &self.tracks {
            track.player.play();
        }
        self.started_at = Some(Instant::now());
        Ok(())
    }

    pub fn pause(&mut self) {
        if self.started_at.is_some() {
            self.position = self.position();
            self.started_at = None;
            for track in &self.tracks {
                track.player.pause();
            }
        }
    }

    pub fn seek(&mut self, at: Duration, settings: PlaybackSettings) -> io::Result<()> {
        self.stop_speaker_sample();
        let was_playing = self.is_playing();
        let at = at.min(self.duration);
        let (tracks, duration) =
            build_tracks(&self.files, &self._stream, at, self.duration, settings)?;
        self.tracks = tracks;
        self.duration = duration;
        self.position = at.min(duration);
        let play = was_playing && self.position < self.duration;
        if play {
            for track in &self.tracks {
                track.player.play();
            }
        }
        self.started_at = play.then(Instant::now);
        Ok(())
    }

    pub fn set_volume(&self, kind: TrackKind, volume: f32, muted: bool) {
        for track in self.tracks.iter().filter(|track| track.kind == kind) {
            track.player.set_volume(if muted { 0.0 } else { volume });
        }
    }

    pub fn speaker_sample(&self) -> Option<&str> {
        self.sample.as_ref().map(|sample| sample.cluster.as_str())
    }

    pub fn stop_speaker_sample(&mut self) {
        if let Some(sample) = self.sample.take() {
            sample.player.stop();
        }
    }

    pub fn finish_speaker_sample(&mut self) {
        if self
            .sample
            .as_ref()
            .is_some_and(|sample| sample.player.empty())
        {
            self.stop_speaker_sample();
        }
    }

    pub fn play_speaker_sample(
        &mut self,
        cluster: String,
        path: &Path,
        start: Duration,
        end: Duration,
        settings: PlaybackSettings,
    ) -> io::Result<()> {
        let kind = track_kind(path)
            .ok_or_else(|| io::Error::other("Could not identify the speaker's audio track."))?;
        let source = retained_audio_slice(path, start, end)?
            .ok_or_else(|| io::Error::other("The speaker sample is outside the retained audio."))?;
        let player = Player::connect_new(self._stream.mixer());
        player.pause();
        player.set_volume(settings.get(kind).volume);
        player.append(source);
        self.pause();
        self.stop_speaker_sample();
        player.play();
        self.sample = Some(SpeakerSample { cluster, player });
        Ok(())
    }
}

pub(super) fn retained_audio_slice(
    path: &Path,
    start: Duration,
    end: Duration,
) -> io::Result<Option<impl Source + use<>>> {
    let mut decoder = Decoder::try_from(File::open(path)?).map_err(io::Error::other)?;
    let end = decoder
        .total_duration()
        .map_or(end, |length| length.min(end));
    if start >= end {
        return Ok(None);
    }
    if !start.is_zero() {
        decoder.try_seek(start).map_err(io::Error::other)?;
    }
    Ok(Some(decoder.take_duration(end - start)))
}

fn build_tracks(
    files: &[PathBuf],
    stream: &MixerDeviceSink,
    at: Duration,
    fallback_duration: Duration,
    settings: PlaybackSettings,
) -> io::Result<(Vec<Track>, Duration)> {
    let mut tracks = Vec::new();
    let mut duration = Duration::ZERO;
    let mut unknown_duration = false;
    for path in files {
        let Some(kind) = track_kind(path) else {
            continue;
        };
        let mut decoder = Decoder::try_from(File::open(path)?).map_err(io::Error::other)?;
        let track_duration = decoder.total_duration();
        if let Some(track_duration) = track_duration {
            duration = duration.max(track_duration);
        } else {
            unknown_duration = true;
        }
        let player = Player::connect_new(stream.mixer());
        player.pause();
        let track_settings = settings.get(kind);
        player.set_volume(if track_settings.muted {
            0.0
        } else {
            track_settings.volume
        });
        if track_duration.is_none_or(|length| at < length) {
            if !at.is_zero() {
                decoder.try_seek(at).map_err(io::Error::other)?;
            }
            player.append(decoder);
        }
        tracks.push(Track { kind, player });
    }
    if duration.is_zero() || unknown_duration {
        duration = duration.max(fallback_duration);
    }
    Ok((tracks, duration))
}

fn track_kind(path: &Path) -> Option<TrackKind> {
    match path.file_stem()?.to_str()?.to_ascii_lowercase().as_str() {
        "local" => Some(TrackKind::Microphone),
        "remote" => Some(TrackKind::Meeting),
        _ => None,
    }
}

/// Reuse the notebook's checked elapsed-time parser (including decimal milliseconds).
pub(super) fn parse_elapsed(value: &str) -> Option<Duration> {
    let value = value.trim();
    if value.len() > 32
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b':' | b'.'))
    {
        return None;
    }
    sonafolio_notebook::exports::parse_elapsed(value).map(Duration::from_millis)
}

pub(super) fn render_controls(
    view: PlaybackView<'_>,
    cx: &mut Context<Reader>,
) -> impl IntoElement {
    let PlaybackView {
        playback,
        files,
        settings,
        follow,
        selected_ms,
        fallback_duration_ms,
        seek_input,
    } = view;
    let locale = language(cx);
    let palette = colors(cx);
    let position = playback.map_or_else(|| Duration::from_millis(selected_ms), Playback::position);
    let duration = playback.map_or_else(
        || Duration::from_millis(fallback_duration_ms),
        Playback::duration,
    );
    let playing = playback.is_some_and(Playback::is_playing);
    let mut tracks = div().flex().flex_wrap().gap_3();
    for kind in available_tracks(files) {
        let state = settings.get(kind);
        let label = match kind {
            TrackKind::Microphone => locale.text("playback-microphone"),
            TrackKind::Meeting => locale.text("meeting-audio"),
        };
        let track = [("track", label.to_owned())];
        let mute_label = locale.message(
            if state.muted {
                "playback-unmute-track"
            } else {
                "playback-mute-track"
            },
            &track,
        );
        let mute_icon = match kind {
            TrackKind::Microphone => MediaIcon::microphone(state.muted),
            TrackKind::Meeting if state.muted => MediaIcon::SpeakerOff,
            TrackKind::Meeting => MediaIcon::Speaker,
        };
        let volume_percent = (state.volume.clamp(0.0, 1.0) * 100.0).round() as u8;
        tracks = tracks.child(
            div()
                .id(match kind {
                    TrackKind::Microphone => "playback-microphone-controls",
                    TrackKind::Meeting => "playback-meeting-controls",
                })
                .role(Role::Group)
                .aria_label(locale.message(
                    "percent-volume",
                    &[
                        ("label", (label).to_string()),
                        ("volume-percent", (volume_percent).to_string()),
                    ],
                ))
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(div().text_sm().child(label))
                .child(media_action(
                    match kind {
                        TrackKind::Microphone => "playback-microphone-mute",
                        TrackKind::Meeting => "playback-meeting-mute",
                    },
                    mute_label,
                    mute_icon,
                    move |reader, cx| reader.toggle_track_mute(kind, cx),
                    cx,
                ))
                .child(media_action(
                    match kind {
                        TrackKind::Microphone => "playback-microphone-volume-down",
                        TrackKind::Meeting => "playback-meeting-volume-down",
                    },
                    locale.message("playback-decrease-volume", &track),
                    MediaIcon::VolumeDown,
                    move |reader, cx| reader.adjust_track_volume(kind, -0.1, cx),
                    cx,
                ))
                .child(div().text_sm().child(format!("{volume_percent}%")))
                .child(media_action(
                    match kind {
                        TrackKind::Microphone => "playback-microphone-volume-up",
                        TrackKind::Meeting => "playback-meeting-volume-up",
                    },
                    locale.message("playback-increase-volume", &track),
                    MediaIcon::VolumeUp,
                    move |reader, cx| reader.adjust_track_volume(kind, 0.1, cx),
                    cx,
                )),
        );
    }

    let position_label = format!(
        "{} / {}",
        timestamp(duration_ms(position)),
        timestamp(duration_ms(duration)),
    );
    div()
        .id("playback-controls")
        .role(Role::Group)
        .aria_label(locale.text("audio-playback-controls"))
        .flex()
        .flex_col()
        .gap_2()
        .rounded_md()
        .bg(palette.surface)
        .p_3()
        .child(
            div()
                .id("playback-position")
                .role(Role::Status)
                .aria_label(position_label.clone())
                .text_sm()
                .child(position_label),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(button(
                    "playback-back-10",
                    locale.text("playback-10-s").into(),
                    |reader, cx| reader.step_playback(false, cx),
                    cx,
                ))
                .child(media_action(
                    "playback-toggle",
                    if playing {
                        locale.text("pause")
                    } else {
                        locale.text("play")
                    },
                    MediaIcon::playback(playing),
                    Reader::toggle_playback,
                    cx,
                ))
                .child(button(
                    "playback-forward-10",
                    locale.text("playback-playback-10-s").into(),
                    |reader, cx| reader.step_playback(true, cx),
                    cx,
                ))
                .child(button(
                    "playback-go-to",
                    locale.text("go-to-time").into(),
                    Reader::seek_playback_input,
                    cx,
                ))
                .child(div().min_w(px(140.)).child(seek_input.clone()))
                .child(button(
                    "playback-follow",
                    if follow {
                        locale.text("following-playback")
                    } else {
                        locale.text("follow-playback")
                    }
                    .into(),
                    Reader::toggle_follow_playback,
                    cx,
                )),
        )
        .child(tracks)
}

fn available_tracks(files: &[PathBuf]) -> Vec<TrackKind> {
    let mut tracks = Vec::new();
    for path in files {
        let Some(kind) = track_kind(path) else {
            continue;
        };
        if !tracks.contains(&kind) {
            tracks.push(kind);
        }
    }
    tracks
}

fn duration_ms(duration: Duration) -> u64 {
    duration.as_millis().min(u128::from(u64::MAX)) as u64
}

impl Reader {
    pub(super) fn toggle_track_mute(&mut self, kind: TrackKind, cx: &mut Context<Self>) {
        let settings = self.playback_settings.get_mut(kind);
        settings.muted = !settings.muted;
        if let Some(playback) = &self.playback {
            playback.set_volume(kind, settings.volume, settings.muted);
        }
        cx.notify();
    }

    pub(super) fn adjust_track_volume(
        &mut self,
        kind: TrackKind,
        adjustment: f32,
        cx: &mut Context<Self>,
    ) {
        let settings = self.playback_settings.get_mut(kind);
        settings.volume = (settings.volume + adjustment).clamp(0.0, 1.0);
        if let Some(playback) = &self.playback {
            playback.set_volume(kind, settings.volume, settings.muted);
        }
        cx.notify();
    }

    pub(super) fn step_playback(&mut self, forward: bool, cx: &mut Context<Self>) {
        let current = self.playback.as_ref().map_or_else(
            || {
                self.notebook
                    .as_ref()
                    .and_then(|book| book.transcript.get(self.selected))
                    .map_or(Duration::ZERO, |row| Duration::from_millis(row.start_ms))
            },
            Playback::position,
        );
        let next = if forward {
            current.saturating_add(SEEK_STEP)
        } else {
            current.saturating_sub(SEEK_STEP)
        };
        self.seek_playback(next, cx);
    }

    pub(super) fn toggle_follow_playback(&mut self, cx: &mut Context<Self>) {
        self.follow_playback = !self.follow_playback;
        if self.follow_playback {
            self.update_followed_row(cx);
        }
        cx.notify();
    }

    pub(super) fn seek_playback_input(&mut self, cx: &mut Context<Self>) {
        let value = self.playback_seek.read(cx).value().to_owned();
        let Some(position) = parse_elapsed(&value) else {
            self.status = language(cx).text("enter-a-time-like-03-25-or").into();
            cx.notify();
            return;
        };
        self.seek_playback(position, cx);
    }

    pub(super) fn seek_playback(&mut self, position: Duration, cx: &mut Context<Self>) {
        let Some(book) = self.notebook.as_ref() else {
            return;
        };
        if book.audio.is_empty() {
            return;
        }
        let files = book.audio.clone();
        let duration = Duration::from_millis(book.duration_ms);
        let result = if let Some(playback) = &mut self.playback {
            playback.seek(position, self.playback_settings)
        } else {
            Playback::open(&files, duration, position, false, self.playback_settings)
                .map(|playback| self.playback = Some(playback))
        };
        match result {
            Ok(()) => {
                self.status.clear();
                self.select_row_at_position(
                    self.playback.as_ref().map_or(0, |playback| {
                        playback.position().as_millis().min(u128::from(u64::MAX)) as u64
                    }),
                    cx,
                );
            }
            Err(error) => {
                self.status = language(cx).message(
                    "could-not-seek-retained-audio",
                    &[("error", (error).to_string())],
                )
            }
        }
        cx.notify();
    }

    pub(super) fn update_followed_row(&mut self, cx: &mut Context<Self>) {
        if !self.follow_playback {
            return;
        }
        let position = self.playback.as_ref().map_or(0, |playback| {
            playback.position().as_millis().min(u128::from(u64::MAX)) as u64
        });
        self.select_row_at_position(position, cx);
    }

    fn select_row_at_position(&mut self, position: u64, cx: &mut Context<Self>) {
        let Some(book) = &self.notebook else { return };
        let row = book
            .transcript
            .partition_point(|row| row.start_ms <= position)
            .checked_sub(1);
        if let Some(index) = row.filter(|index| *index != self.selected) {
            self.selected = index;
            self.list.scroll_to_reveal_item(index);
            cx.notify();
        }
    }
}

impl Reader {
    pub(super) fn choose_playback_output(&mut self, cx: &mut Context<Self>) {
        if self.playback_outputs.take().is_none() {
            match rodio::cpal::default_host().output_devices() {
                Ok(devices) => {
                    self.playback_outputs = Some(
                        devices
                            .filter_map(|device| {
                                Some((
                                    device.description().ok()?.name().to_owned(),
                                    device.id().ok()?,
                                ))
                            })
                            .collect(),
                    )
                }
                Err(err) => self.status = err.to_string(),
            }
        }
        cx.notify();
    }
    pub(super) fn select_playback_output(
        &mut self,
        output: Option<DeviceId>,
        cx: &mut Context<Self>,
    ) {
        let Some(book) = self.notebook.as_ref() else {
            return;
        };
        if book.audio.is_empty() {
            return;
        }
        let at = self.playback.as_ref().map_or_else(
            || Duration::from_millis(book.transcript.get(self.selected).map_or(0, |r| r.start_ms)),
            Playback::position,
        );
        let playing = self.playback.as_ref().is_some_and(Playback::is_playing);
        match Playback::open_on(
            &book.audio,
            Duration::from_millis(book.duration_ms),
            at,
            playing,
            self.playback_settings,
            output,
        ) {
            Ok(playback) => {
                self.playback = Some(playback);
                self.playback_outputs = None;
                self.status.clear();
                if playing {
                    self.start_playback_clock(cx);
                }
            }
            Err(error) => {
                self.status = language(cx).message(
                    "could-not-play-the-retained-audio",
                    &[("error", error.to_string())],
                )
            }
        }
        cx.notify();
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a real output device and SONAFOLIO_PLAYBACK_FIXTURE directory"]
    fn open_retained_tracks_without_playing_private_audio() {
        let root = PathBuf::from(std::env::var_os("SONAFOLIO_PLAYBACK_FIXTURE").unwrap());
        let files = [root.join("local.flac"), root.join("remote.flac")];
        let mut output = Playback::open(
            &files,
            Duration::ZERO,
            Duration::ZERO,
            false,
            PlaybackSettings::default(),
        )
        .unwrap();
        assert_eq!(output.tracks.len(), 2);
        assert!(output.duration() > Duration::ZERO);
        output
            .seek(output.duration() / 2, PlaybackSettings::default())
            .unwrap();
        assert!(!output.is_playing() && !output.output_lost());
    }

    #[test]
    fn speaker_sample_seeks_and_stops_at_the_requested_boundaries() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("remote.wav");
        let mut wav = Vec::new();
        let frames: u32 = 16_000;
        let data_bytes = frames * 2;
        wav.extend(b"RIFF");
        wav.extend((36 + data_bytes).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes()); // PCM format description size.
        wav.extend(1u16.to_le_bytes()); // PCM.
        wav.extend(1u16.to_le_bytes()); // Mono.
        wav.extend(frames.to_le_bytes()); // 16 kHz.
        wav.extend(data_bytes.to_le_bytes()); // Bytes per second.
        wav.extend(2u16.to_le_bytes()); // Block size.
        wav.extend(16u16.to_le_bytes()); // Bits per sample.
        wav.extend(b"data");
        wav.extend(data_bytes.to_le_bytes());
        for frame in 0..frames {
            let sample: i16 = if (8_000..12_000).contains(&frame) {
                16_384
            } else {
                -16_384
            };
            wav.extend(sample.to_le_bytes());
        }
        std::fs::write(&file, wav).unwrap();
        let output = retained_audio_slice(
            &file,
            Duration::from_millis(500),
            Duration::from_millis(750),
        )
        .unwrap()
        .unwrap()
        .collect::<Vec<_>>();
        // Rodio may round the cutoff down by one frame.
        assert!((3_999..=4_000).contains(&output.len()));
        assert!(output.iter().all(|sample| *sample == 0.5));
        assert!(
            retained_audio_slice(&file, Duration::from_secs(2), Duration::from_secs(3))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn checked_elapsed_parser_accepts_supported_shapes() {
        assert_eq!(parse_elapsed("3:25"), Some(Duration::from_secs(205)));
        assert_eq!(parse_elapsed("1:03:25"), Some(Duration::from_secs(3_805)));
        assert_eq!(parse_elapsed("123:59"), Some(Duration::from_secs(7_439)));
        assert_eq!(
            parse_elapsed("2:03.5"),
            Some(Duration::from_millis(123_500))
        );
    }

    #[test]
    fn checked_elapsed_parser_rejects_bad_fields_and_overflow() {
        for invalid in [
            "",
            "1:60",
            "1:2:60",
            "1:60:00",
            "+1:00",
            "1:00:00:00",
            "18446744073709551615:00",
        ] {
            assert_eq!(parse_elapsed(invalid), None, "{invalid:?}");
        }
    }
}
