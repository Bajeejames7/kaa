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
    /// Snappy, no overshoot to speak of (dock magnification, hovers).
    pub fn new(v: f32) -> Self {
        Spring { value: v, target: v, velocity: 0.0, stiffness: 420.0, damping: 38.0 }
    }
    /// Slight bounce (popups opening, dock bounce).
    pub fn bouncy(v: f32) -> Self {
        Spring { value: v, target: v, velocity: 0.0, stiffness: 300.0, damping: 20.0 }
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
