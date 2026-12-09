//! Threaded decoding, events and speed through the standard headless registry.
use playback::*;
use std::{cell::Cell, path::PathBuf, rc::Rc, time::Duration};

#[derive(Clone, Default)]
struct ManualClock(Rc<Cell<Duration>>);

impl Clock for ManualClock {
    fn now(&self) -> Duration {
        self.0.get()
    }
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

fn headless() -> (Player, ManualClock) {
    let mut builder = PlayerBuilder::headless();
    let clock = ManualClock::default();
    let player = Player::with_clock(builder.registry().clone(), Box::new(clock.clone()));
    (player, clock)
}

#[test]
fn wave_fixture_plays_to_the_end_at_four_times_speed() -> Result<()> {
    let (mut player, clock) = headless();
    player.set_speed(4.0)?;
    let info = player.open(fixture("pcm.wav"))?;
    assert!(info.audio.is_some());
    let duration = player.duration().expect("WAVE reports its duration");
    assert_eq!(player.media_info(), Some(info));

    let mut delivered = 0;
    let mut state = PlaybackState::Playing;
    // A quarter of the media duration on the wall clock reaches the end.
    clock.0.set(duration / 4 + Duration::from_millis(1));
    for _ in 0..10_000 {
        let poll = player.poll()?;
        delivered += usize::from(poll.audio.is_some());
        state = poll.state;
        if state == PlaybackState::Ended {
            assert_eq!(poll.position, duration);
            break;
        }
    }
    assert_eq!(state, PlaybackState::Ended);
    assert!(delivered > 0);
    let events: Vec<_> = player.drain_events().collect();
    assert_eq!(events.first(), Some(&PlayerEvent::FileLoaded(info)));
    assert_eq!(
        &events[events.len() - 2..],
        [
            PlayerEvent::EndOfFile,
            PlayerEvent::StateChanged(PlaybackState::Ended)
        ]
    );
    Ok(())
}

#[test]
fn raw_video_fixture_seeks_on_the_worker_and_reports_media_info() -> Result<()> {
    let (mut player, _clock) = headless();
    let info = player.open(fixture("planar.y4m"))?;
    let format = info.video.expect("YUV4MPEG2 has video");
    assert!(format.width > 0 && format.height > 0);
    let first = player.poll()?.video.expect("first frame is due at zero");
    assert_eq!(first.timestamp, Duration::ZERO);
    player.pause()?;
    player.seek(Duration::ZERO)?;
    assert_eq!(
        player.drain_events().last(),
        Some(PlayerEvent::SeekCompleted(Duration::ZERO))
    );
    player.resume()?;
    let again = player.poll()?.video.expect("seek restores the first frame");
    assert_eq!(again.timestamp, Duration::ZERO);
    player.close()?;
    assert_eq!(player.media_info(), None);
    Ok(())
}
