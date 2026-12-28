//! Live tokens-per-second estimate in the prompt footer, counted from stream deltas.
//!
//! Port of the TS fork's `feature-plugins/prompt/tokens-per-second.tsx` (itself
//! a port of v1's `util/token-rate.ts`): the core counter is undefined whenever
//! the provider delivers no usage timing, so this cell estimates the rate
//! client-side from `session.text.delta` and `session.reasoning.delta`
//! (characters / 4, fractional, so short deltas still move the meter). The
//! cell is permanent and reads `out ~0 tk/s` idle, so it never moves in and
//! out of the layout. A stalled stream reads 0 instead of freezing.

use opencode_api::generated::{SessionReasoningDelta, SessionTextDelta, V2Event};
use opencode_plugin::abi::v2::{Node, Place, Surface};
use opencode_plugin::abi::{self, Layout, Placement, Span, Wrap};
use opencode_plugin::slot;

use super::{hidden, kept};

use crate::prelude::*;

const WINDOW_MS: i64 = 1000;
const ROOT: &str = "tokens-per-second";

pub fn plugin() -> abi::Plugin {
    abi::Plugin { id: "opencode.prompt.tokens-per-second", setup }
}

#[derive(Default)]
struct Meter {
    samples: Vec<(i64, f64)>,
}

impl Meter {
    /// Tokens are monotonic for one assistant message; out-of-order or duplicate
    /// updates are ignored. Several deltas in the same millisecond keep the last
    /// cumulative count instead of counting one batch as many samples.
    fn add(&mut self, tokens: f64, at: i64) {
        if let Some(&(last_at, last_tokens)) = self.samples.last() {
            if tokens <= last_tokens {
                return;
            }
            if last_at == at {
                if let Some(last) = self.samples.last_mut() {
                    last.1 = tokens;
                }
                return;
            }
        }
        self.samples.push((at, tokens));
        self.prune(at);
    }

    fn reset(&mut self) {
        self.samples.clear();
    }

    fn rate(&mut self, at: i64) -> f64 {
        self.prune(at);
        if self.samples.len() < 2 {
            return 0.0;
        }
        let (first_at, first_tokens) = self.samples[0];
        let (last_at, last_tokens) = *self.samples.last().unwrap();
        // A stalled stream reads 0 so the cell falls back to idle instead of
        // freezing at the last value.
        if at - last_at > WINDOW_MS {
            return 0.0;
        }
        let elapsed = (last_at - first_at) as f64 / 1000.0;
        if elapsed <= 0.0 {
            return 0.0;
        }
        (last_tokens - first_tokens) / elapsed
    }

    fn prune(&mut self, at: i64) {
        let window_start = at - WINDOW_MS;
        let mut drop = 0;
        while drop + 2 < self.samples.len() && self.samples[drop].0 < window_start {
            drop += 1;
        }
        if drop > 0 {
            self.samples.drain(..drop);
        }
    }
}

#[derive(Default)]
struct State {
    meter: RefCell<Meter>,
    message_id: RefCell<Option<String>>,
    characters: Cell<f64>,
    latest_delta_at: Cell<Option<i64>>,
    /// The rate the footer cell shows, rounded.
    shown: Cell<i64>,
    /// The rate the cell last drew; an unchanged rate keeps the cell instead of
    /// repainting it on every delta batch.
    drawn: Cell<Option<i64>>,
    /// When the shown rate was last recomputed, on the host clock. Like the TS
    /// timer (`REFRESH_MS`), a batch may recompute at most once per window: a
    /// background stream must not repaint the cell on every delta.
    refreshed_at: Cell<Option<i64>>,
}

fn setup(setup: &mut abi::Setup) -> Result<(), String> {
    let state = Rc::new(State::default());
    let counted = state.clone();
    setup.on_deltas(move |host, events| {
        let Some(session) = routed(host) else { return };
        let mut changed = false;
        for event in events {
            let (delta_session, message_id, delta) = match event {
                V2Event::SessionTextDelta(event) => delta_of(event),
                V2Event::SessionReasoningDelta(event) => reasoning_of(event),
                _ => continue,
            };
            if delta_session != session {
                continue;
            }
            if counted.message_id.borrow().as_deref() != Some(message_id.as_str()) {
                *counted.message_id.borrow_mut() = Some(message_id);
                counted.characters.set(0.0);
                counted.meter.borrow_mut().reset();
                counted.latest_delta_at.set(None);
                counted.refreshed_at.set(None);
                counted.shown.set(0);
            }
            counted.characters.set(counted.characters.get() + delta.chars().count() as f64);
            // Fractional estimate so short deltas still move the meter. The meter runs
            // on the host's clock (`Host::app().now()`, the clock tests advance), not the
            // wall clock: with wall time a background session's deltas would move the
            // rate and repaint the visible footer on every batch.
            let tokens = counted.characters.get() / 4.0;
            let now = now_ms(host);
            counted.meter.borrow_mut().add(tokens, now);
            counted.latest_delta_at.set(Some(now));
            changed = true;
        }
        if changed {
            refresh(&counted, host);
        }
    });

    // The footer cell is permanent (idle `out ~0 tk/s`) and shows only with details.
    // It re-renders only when the shown rate actually changes: `on_deltas` still runs
    // per batch, but a redraw with an unchanged rate must not repaint the footer on
    // every streamed delta (frames the background-stream tests forbid).
    let shown = state.clone();
    setup.surface(Surface::new(ROOT, Place::Slot(Placement::append(slot::PROMPT_FOOTER)), move |cx| {
        let changed = &cx.input.changed;
        let details =
            cx.input.slot.as_ref().and_then(|slot| slot.prompt.as_ref()).is_none_or(|prompt| prompt.show_details);
        if !(changed.all || changed.local || changed.woken) {
            return kept(ROOT);
        }
        if !details {
            return hidden(ROOT);
        }
        let rate = shown.shown.get();
        if shown.drawn.get() == Some(rate) && !changed.all {
            return kept(ROOT);
        }
        shown.drawn.set(Some(rate));
        Node::text([Span::new(format!("out ~{rate} tk/s")).fg("text.muted")])
            .wrap(Wrap::None)
            .layout(Layout::default().shrink(false))
            .with_id(ROOT)
    }));

    Ok(())
}

/// Recomputes the shown rate from the meter at the host clock's `now` (the TS `refresh`).
/// Throttled to once per window, like the TS timer: a batch inside the window
/// keeps the shown rate, so a background stream cannot move the cell per delta.
fn refresh(state: &State, host: &dyn abi::Host) {
    let now = now_ms(host);
    if state.refreshed_at.get().is_some_and(|at| now - at < WINDOW_MS) {
        return;
    }
    state.refreshed_at.set(Some(now));
    let rate = state.meter.borrow_mut().rate(now).round() as i64;
    state.shown.set(rate.max(0));
}

/// The routed session of `host`, if one shows.
fn routed(host: &dyn abi::Host) -> Option<String> {
    match host.route() {
        abi::Route::Session { id } => Some(id),
        _ => None,
    }
}

fn delta_of(event: &SessionTextDelta) -> (String, String, &str) {
    (event.data.session_id.0.clone(), event.data.assistant_message_id.0.clone(), event.data.delta.as_str())
}

fn reasoning_of(event: &SessionReasoningDelta) -> (String, String, &str) {
    (event.data.session_id.0.clone(), event.data.assistant_message_id.0.clone(), event.data.delta.as_str())
}

fn now_ms(host: &dyn abi::Host) -> i64 {
    // The host clock the tests advance, read through the setting the host answers
    // with its current time; the meter only needs differences. Without an answer
    // (a host without the setting) the rate stays frozen instead of ticking.
    host.setting("session.now").and_then(|value| value.as_i64()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_meter_counts_monotonic_cumulative_tokens() {
        let mut meter = Meter::default();
        meter.add(10.0, 0);
        meter.add(10.0, 100);
        meter.add(5.0, 200);
        assert_eq!(meter.rate(200), 0.0);
        meter.add(60.0, 500);
        assert_eq!(meter.rate(500), 100.0);
    }

    #[test]
    fn several_deltas_in_one_millisecond_keep_the_last_cumulative_count() {
        let mut meter = Meter::default();
        meter.add(10.0, 0);
        meter.add(20.0, 0);
        meter.add(110.0, 1000);
        // The same-millisecond batch collapsed to (0, 20), so the rate over the
        // window is (110 - 20) / 1s, exactly as the TS meter computes it.
        assert_eq!(meter.rate(1000), 90.0);
    }

    #[test]
    fn a_stalled_stream_reads_zero() {
        let mut meter = Meter::default();
        meter.add(10.0, 0);
        meter.add(110.0, 500);
        assert_eq!(meter.rate(500), 200.0);
        assert_eq!(meter.rate(1501), 0.0);
    }

    #[test]
    fn the_window_prunes_old_samples_but_keeps_two() {
        let mut meter = Meter::default();
        meter.add(10.0, 0);
        meter.add(20.0, 100);
        meter.add(30.0, 5000);
        assert_eq!(meter.samples.len(), 2);
        meter.reset();
        assert!(meter.samples.is_empty());
        assert_eq!(meter.rate(5000), 0.0);
    }
}
