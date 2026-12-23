//! Springs for macOS-like motion. Step them on `Event::Tick` and stop
//! animating once every spring reports `settled()`.

#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub value: f32,
    pub target: f32,
    pub velocity: f32,
    pub stiffness: f32,
    pub damping: f32,
}

impl Spring {
    /// A spring described the way Apple does (SwiftUI `.spring(response:dampingFraction:)`):
    /// `response` = seconds for one undamped oscillation, `damping` 1.0 = no overshoot.
    pub fn apple(v: f32, response: f32, damping: f32) -> Self {
        let omega = std::f32::consts::TAU / response.max(0.02);
        Spring { value: v, target: v, velocity: 0.0, stiffness: omega * omega, damping: 2.0 * damping * omega }
    }
    /// Smooth, no visible overshoot (slides, hides, hovers).
    pub fn new(v: f32) -> Self {
        Self::apple(v, 0.30, 0.95)
    }
    /// macOS popovers and menus: quick with a barely-there settle (~1-2% overshoot).
    /// Was response 0.36 / damping 0.58, which overshot ~10% and looked toy-like.
    pub fn bouncy(v: f32) -> Self {
        Self::apple(v, 0.32, 0.80)
    }
    /// Dock magnification: icons track the pointer almost immediately, like macOS.
    pub fn tracking(v: f32) -> Self {
        Self::apple(v, 0.16, 0.92)
    }
    pub fn set(&mut self, target: f32) {
        self.target = target;
    }
    pub fn snap(&mut self, v: f32) {
        self.value = v;
        self.target = v;
        self.velocity = 0.0;
    }
    /// Advance by `dt` seconds (sub-stepped for stability).
    pub fn step(&mut self, dt: f32) {
        // NaN fails both comparisons, so test the positive case.
        if !(dt > 0.0) {
            return;
        }
        let dt = dt.min(0.05);
        let steps = ((dt / 0.004).ceil() as usize).clamp(1, 16);
        let h = dt / steps as f32;
        for _ in 0..steps {
            let force = -self.stiffness * (self.value - self.target) - self.damping * self.velocity;
            self.velocity += force * h;
            self.value += self.velocity * h;
        }
        if self.settled() {
            self.value = self.target;
            self.velocity = 0.0;
        }
    }
    pub fn settled(&self) -> bool {
        (self.value - self.target).abs() < 0.002 * self.target.abs().max(1.0) && self.velocity.abs() < 0.01
    }
}

pub fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0) - 1.0;
    t * t * t + 1.0
}
