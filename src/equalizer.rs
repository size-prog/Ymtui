use serde::{Deserialize, Serialize};

pub const FREQUENCIES: [f64; 31] = [
    20., 25., 31.5, 40., 50., 63., 80., 100., 125., 160., 200., 250., 315., 400., 500., 630., 800.,
    1000., 1250., 1600., 2000., 2500., 3150., 4000., 5000., 6300., 8000., 10000., 12500., 16000.,
    20000.,
];
pub const PRESETS: [&str; 12] = [
    "Ровный",
    "Бас",
    "Меньше баса",
    "Высокие",
    "Вокал",
    "Рок",
    "Поп",
    "Джаз",
    "Классика",
    "Электроника",
    "Акустика",
    "Ночной",
];
pub const ROWS: usize = 5 + FREQUENCIES.len();

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Equalizer {
    pub enabled: bool,
    pub preamp: f64,
    pub auto_headroom: bool,
    pub gains: [f64; 31],
    pub preset: Option<usize>,
}
impl Default for Equalizer {
    fn default() -> Self {
        Self {
            enabled: false,
            preamp: 0.,
            auto_headroom: true,
            gains: [0.; 31],
            preset: Some(0),
        }
    }
}
impl Equalizer {
    pub fn sanitize(&mut self) {
        self.preamp = finite_gain(self.preamp);
        for gain in &mut self.gains {
            *gain = finite_gain(*gain);
        }
        if self.preset.is_some_and(|p| p >= PRESETS.len()) {
            self.preset = None;
        }
    }
    pub fn preset_label(&self) -> &str {
        self.preset
            .and_then(|i| PRESETS.get(i).copied())
            .unwrap_or("Свой")
    }
    pub fn select_preset(&mut self, delta: isize) {
        let index =
            (self.preset.unwrap_or(0) as isize + delta).rem_euclid(PRESETS.len() as isize) as usize;
        // Ten anchor points, interpolated in log-frequency space to third octaves.
        let curves: [[f64; 10]; 12] = [
            [0.; 10],
            [7., 6., 5., 3., 1., 0., 0., 0., 0., 0.],
            [-7., -6., -5., -3., -1., 0., 0., 0., 0., 0.],
            [0., 0., 0., 0., 0., 1., 2., 4., 5., 6.],
            [-4., -3., -2., 0., 2., 4., 4., 2., 0., -2.],
            [5., 4., 2., -1., -2., 1., 3., 4., 4., 3.],
            [-1., 1., 3., 4., 2., 0., -1., -1., 2., 3.],
            [3., 2., 1., 2., -1., -1., 0., 2., 3., 4.],
            [3., 2., 1., 0., -1., -1., 0., 1., 2., 3.],
            [6., 5., 3., 0., -2., 0., 2., 4., 5., 4.],
            [2., 2., 1., 0., 2., 3., 2., 2., 3., 2.],
            [-6., -5., -3., -1., 2., 3., 2., 0., -2., -4.],
        ];
        for (i, gain) in self.gains.iter_mut().enumerate() {
            let x = i as f64 * 9. / 30.;
            let lo = x.floor() as usize;
            let hi = (lo + 1).min(9);
            *gain = ((curves[index][lo] * (1. - x.fract()) + curves[index][hi] * x.fract()) * 2.)
                .round()
                / 2.;
        }
        self.preset = Some(index);
        self.preamp = 0.;
        self.enabled = true;
    }
    pub fn headroom(&self) -> f64 {
        if self.auto_headroom {
            // Offset the largest boost; the limiter catches overlapping peaks.
            (self.preamp + self.gains.iter().copied().fold(0., f64::max)).max(0.)
        } else {
            0.
        }
    }
    pub fn filter(&self) -> String {
        if !self.enabled {
            return String::new();
        }
        let mut filters = vec![format!("volume={}dB", self.preamp - self.headroom())];
        for (frequency, gain) in FREQUENCIES.iter().zip(self.gains) {
            if gain != 0. {
                filters.push(format!("equalizer=f={frequency}:t=o:w=0.333333:g={gain}"));
            }
        }
        // A final limiter catches combined peaks; level=false avoids automatic boost.
        filters.push("alimiter=limit=0.98:level=false".into());
        format!("lavfi=[{}]", filters.join(","))
    }
}
fn finite_gain(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(-24., 24.)
    } else {
        0.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn presets_wrap_and_filters_have_third_octave_bands() {
        let mut eq = Equalizer::default();
        assert!(eq.filter().is_empty());
        eq.select_preset(-1);
        assert_eq!(eq.preset, Some(11));
        assert!(eq.filter().contains("equalizer=f=20:t=o:w=0.333333:g=-6"));
        assert!(eq.filter().contains("alimiter="));
        eq.select_preset(1);
        assert_eq!(eq.gains, [0.; 31]);
    }
    #[test]
    fn invalid_values_are_bounded() {
        let mut eq = Equalizer {
            preamp: f64::NAN,
            ..Default::default()
        };
        eq.gains[0] = 99.;
        eq.preset = Some(999);
        eq.sanitize();
        assert_eq!(eq.preamp, 0.);
        assert_eq!(eq.gains[0], 24.);
        assert_eq!(eq.preset, None);
    }
}
