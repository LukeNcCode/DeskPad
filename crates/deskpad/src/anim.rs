use std::sync::atomic::{AtomicUsize, Ordering};

use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};

static HIGH_RES_TIMER_REFCOUNT: AtomicUsize = AtomicUsize::new(0);

/// Scoped RAII guard for Windows 1ms multimedia timer resolution (`timeBeginPeriod(1)`).
///
/// Why this matters: Windows' default `WM_TIMER` clock tick is 15.625ms (~64Hz), which visibly
/// steps animations on 120Hz/165Hz/240Hz displays. Acquiring this token ONLY while an animation
/// is actively running unlocks true 144–165Hz pacing (`SetTimer(..., 6, ...)`), and dropping it
/// the instant the animation settles restores default Windows idle power efficiency (0% idle cost).
#[derive(Debug)]
pub struct HighResTimerToken {
    active: bool,
}

impl HighResTimerToken {
    pub fn acquire() -> Self {
        let prev = HIGH_RES_TIMER_REFCOUNT.fetch_add(1, Ordering::AcqRel);
        if prev == 0 {
            unsafe {
                let _ = timeBeginPeriod(1);
            }
        }
        Self { active: true }
    }
}

impl Drop for HighResTimerToken {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            let prev = HIGH_RES_TIMER_REFCOUNT.fetch_sub(1, Ordering::AcqRel);
            if prev == 1 {
                unsafe {
                    let _ = timeEndPeriod(1);
                }
            }
        }
    }
}

/// True 2nd-order damped harmonic oscillator spring (Apple UIKit / macOS SwiftUI style).
///
/// Uses sub-stepped semi-implicit Euler integration (`max_substep = 0.004s`) so it stays 100%
/// numerically stable across frame drops while producing organic acceleration, velocity-preserving
/// mid-flight reversals, and plush deceleration tails.
#[derive(Debug, Clone, Copy, Default)]
pub struct Spring1D {
    pub pos: f32,
    pub vel: f32,
}

impl Spring1D {
    pub const fn new(pos: f32) -> Self {
        Self { pos, vel: 0.0 }
    }

    pub fn snap(&mut self, pos: f32) {
        self.pos = pos;
        self.vel = 0.0;
    }

    /// Advances the spring toward `target` over `dt` seconds.
    /// Returns `true` if still in motion, or `false` once cleanly settled onto `target`.
    pub fn step(
        &mut self,
        target: f32,
        dt: f32,
        stiffness: f32,
        damping: f32,
        pos_eps: f32,
        vel_eps: f32,
    ) -> bool {
        let total_dt = dt.clamp(0.0005, 0.05);
        let substeps = ((total_dt / 0.004).ceil() as u32).clamp(1, 16);
        let h = total_dt / substeps as f32;

        for _ in 0..substeps {
            let force = (target - self.pos) * stiffness - self.vel * damping;
            self.vel += force * h;
            self.pos += self.vel * h;
        }

        if (target - self.pos).abs() <= pos_eps && self.vel.abs() <= vel_eps {
            self.pos = target;
            self.vel = 0.0;
            false
        } else {
            true
        }
    }
}

/// Velvety Apple-style quintic ease-out curve (`1 - (1 - t)^5`).
#[inline]
pub fn ease_out_quint(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(5)
}

/// Smooth S-curve (`ease_in_out_cubic`) ideal for graceful dismissal without abrupt pop-out.
#[inline]
pub fn ease_in_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) * 0.5
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_converges_cleanly_even_under_large_dt() {
        let mut s = Spring1D::new(0.0);
        let mut active = true;
        for _ in 0..400 {
            active = s.step(1.0, 0.006, 320.0, 30.5, 0.001, 0.01);
            assert!(s.pos.is_finite() && s.vel.is_finite());
            if !active {
                break;
            }
        }
        assert!(!active);
        assert_eq!(s.pos, 1.0);
        assert_eq!(s.vel, 0.0);

        // Large 50ms frame hitch must stay bounded and converge
        let mut hitch = Spring1D::new(0.0);
        for _ in 0..60 {
            hitch.step(1.0, 0.05, 440.0, 34.0, 0.001, 0.01);
            assert!(hitch.pos.is_finite() && hitch.pos >= -0.2 && hitch.pos <= 1.25);
        }
        assert!((hitch.pos - 1.0).abs() < 0.01);
    }

    #[test]
    fn high_res_timer_token_refcounts_safely() {
        let t1 = HighResTimerToken::acquire();
        let t2 = HighResTimerToken::acquire();
        assert!(HIGH_RES_TIMER_REFCOUNT.load(Ordering::Acquire) >= 2);
        drop(t1);
        assert!(HIGH_RES_TIMER_REFCOUNT.load(Ordering::Acquire) >= 1);
        drop(t2);
        assert_eq!(HIGH_RES_TIMER_REFCOUNT.load(Ordering::Acquire), 0);
    }
}
