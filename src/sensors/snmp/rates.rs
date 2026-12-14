//! Raten aus Zählern

use super::*;

#[derive(Default)]
pub(super) struct Deltas(Mutex<HashMap<String, (f64, Instant)>>);

impl Deltas {
    /// Rate pro Sekunde seit dem letzten Aufruf; `None` beim ersten Wert oder nach einem Zähler-Reset.
    /// Bei 32-Bit-Zählern wird ein Überlauf korrigiert.
    pub(super) fn rate(&self, key: &str, val: &Val, now: Instant) -> Option<f64> {
        let (cur, wrap) = match val {
            Val::Counter32(c) => (*c as f64, Some(4_294_967_296.0)),
            other => (other.as_f64()?, None),
        };
        let prev = self.0.lock().unwrap().insert(key.to_string(), (cur, now));
        let (p, t) = prev?;
        let dt = now.duration_since(t).as_secs_f64();
        if dt <= 0.0 {
            return None;
        }
        let diff = if cur >= p {
            cur - p
        } else {
            // Kleinerer Zählerstand: Überlauf oder Reset (Neustart des Geräts, "clear counters").
            // Als Überlauf zählt es nur, wenn die Differenz unter dem halben Wertebereich liegt; nach einem
            // Reset stand der Zähler meist weit unten, und die "Differenz" wäre fast der ganze Bereich.
            // Das fängt auch den Wechsel von 64- auf 32-Bit-Zähler ab (negative Differenz).
            let w = wrap?;
            let d = cur + w - p;
            if !(0.0..w / 2.0).contains(&d) {
                return None;
            }
            d
        };
        Some(diff / dt)
    }
}

pub(super) fn fmt_bps(bps: f64) -> String {
    match bps {
        b if b >= 1e9 => format!("{:.2} Gbit/s", b / 1e9),
        b if b >= 1e6 => format!("{:.2} Mbit/s", b / 1e6),
        b if b >= 1e3 => format!("{:.1} kbit/s", b / 1e3),
        b => format!("{b:.0} bit/s"),
    }
}

pub(super) fn dynamic(key: String, name: String, unit: Option<String>, primary: bool) -> ChannelSpec {
    ChannelSpec { key: Cow::Owned(key), name: Cow::Owned(name), unit: unit.map(Cow::Owned), primary, default_limits: None }
}
