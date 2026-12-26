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
}

pub(crate) struct Processing {
    enabled: bool,
    preamp: f64,
    bands: Vec<Band>,
}

struct Band {
    b: [f64; 3],
    a: [f64; 2],
    state: [[f64; 2]; 2],
}

impl Band {
    fn peak(frequency: f64, gain: f64, rate: f64) -> Option<Self> {
        // RBJ peaking EQ with a one-third-octave bandwidth.
        let omega = std::f64::consts::TAU * frequency / rate;
        let (sin, cos) = omega.sin_cos();
        let alpha = sin * (std::f64::consts::LN_2 / 6.0 * omega / sin).sinh();
        let amplitude = 10_f64.powf(gain / 40.0);
        let a0 = 1.0 + alpha / amplitude;
        let a2 = (1.0 - alpha / amplitude) / a0;
        // Near Nyquist the bandwidth formula can overflow or round a pole onto the unit circle.
        if !a2.is_finite() || a2.abs() >= 1.0 {
            return None;
        }
        Some(Self {
            b: [
                (1.0 + alpha * amplitude) / a0,
                -2.0 * cos / a0,
                (1.0 - alpha * amplitude) / a0,
            ],
            a: [-2.0 * cos / a0, a2],
            state: [[0.0; 2]; 2],
        })
    }

    fn process(&mut self, frame: &mut [f64; 2]) {
        for (sample, [z1, z2]) in frame.iter_mut().zip(&mut self.state) {
            let output = self.b[0] * *sample + *z1;
            *z1 = self.b[1] * *sample - self.a[0] * output + *z2;
            *z2 = self.b[2] * *sample - self.a[1] * output;
            *sample = output;
        }
    }
}

impl Processing {
    pub(crate) fn new(settings: &Equalizer, rate: u32) -> Self {
        let rate = f64::from(rate);
        let mut settings = settings.clone();
        settings.sanitize();
        let bands = FREQUENCIES
            .into_iter()
            .zip(settings.gains)
            .filter(|&(frequency, gain)| settings.enabled && gain != 0.0 && frequency < rate / 2.0)
            .filter_map(|(frequency, gain)| Band::peak(frequency, gain, rate))
            .collect();
        Self {
            enabled: settings.enabled,
            preamp: 10_f64.powf((settings.preamp - settings.headroom()) / 20.0),
            bands,
        }
    }

    pub(crate) fn reset(&mut self) {
        for band in &mut self.bands {
            band.state = [[0.0; 2]; 2];
        }
    }

    pub(crate) fn frame(&mut self, input: [f32; 2]) -> [f32; 2] {
        if !self.enabled {
            return input;
        }
        let mut frame = input.map(|sample| f64::from(sample) * self.preamp);
        for band in &mut self.bands {
            band.process(&mut frame);
        }
        frame.map(|sample| sample as f32)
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
    fn presets_wrap_and_compute_third_octave_bands() {
        let mut eq = Equalizer::default();
        assert!(Processing::new(&eq, 48_000).bands.is_empty());
        eq.select_preset(-1);
        assert_eq!(eq.preset, Some(11));
        assert_eq!(eq.gains[0], -6.0);
        assert!(!Processing::new(&eq, 48_000).bands.is_empty());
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

    #[test]
    fn headroom_offsets_preamp() {
        let mut eq = Equalizer {
            enabled: true,
            preamp: 24.0,
            ..Default::default()
        };
        assert_eq!(Processing::new(&eq, 48_000).frame([0.5, 0.25]), [0.5, 0.25]);
        eq.auto_headroom = false;
        let [left, right] = Processing::new(&eq, 48_000).frame([0.5, 0.25]);
        assert!((left - 7.924_466).abs() < 0.000_001);
        assert_eq!(left, right * 2.0);
    }
}
