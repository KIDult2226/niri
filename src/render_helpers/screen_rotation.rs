//! An output-local transition. The old scene is frozen, the new one is the live
//! framebuffer, including layer-shell surfaces and any client redraws in flight.
use std::collections::HashMap;
use std::f64::consts::{PI, TAU};
use std::rc::Rc;
use std::time::Duration;

use smithay::backend::renderer::element::{Element, Kind, RenderElement};
use smithay::backend::renderer::gles::{
    Capability, GlesError, GlesFrame, GlesRenderer, GlesTexture, Uniform,
};
use smithay::backend::renderer::Texture as _;
use smithay::utils::{Logical, Physical, Rectangle, Size, Transform};

use super::background_effect::RenderParams;
use super::framebuffer_effect::{FramebufferEffect, FramebufferEffectElement};
use super::shader_element::ShaderRenderElement;
use super::shaders::{ProgramType, Shaders};
use super::solid_color::SolidColorBuffer;
use crate::animation::Animation;

/// Match niri's default desktop backdrop so locked rotation keeps the desktop
/// card motion without flashing the red lock fallback color.
const LOCKED_ROTATION_BACKDROP: [f32; 4] = [0.15, 0.15, 0.15, 1.0];
/// The locked transition starts crossfading to the live frame here. If the
/// lock client has not redrawn for the new size yet, finish the card motion
/// with the old snapshot and crossfade once the live frame arrives instead of
/// freezing at the handoff point.
const LIVE_HANDOFF_START: f64 = 0.42;
const LIVE_HANDOFF_LENGTH: f64 = 0.18;
const LATE_LIVE_FADE: Duration = Duration::from_millis(140);

#[derive(Debug)]
pub(crate) struct ScreenRotation {
    effect: FramebufferEffect,
    animation: Animation,
    previous: GlesTexture,
    start: Pose,
    target: (f64, f64),
    travel: f64,
    pullback: f64,
    previous_uv: [f32; 4],
    locked: bool,
    live_ready: bool,
    late_handoff: bool,
    live_ready_elapsed: Option<Duration>,
}

#[derive(Debug)]
struct Pose {
    width: f64,
    height: f64,
    angle: f64,
    radius: f64,
}

#[derive(Debug)]
pub(super) struct RotationFrame {
    previous: GlesTexture,
    previous_uv: [f32; 4],
    rotation: (f32, f32),
    shape: [f32; 4],
    handoff: f32,
    backdrop: [f32; 4],
}

fn shortest(angle: f64) -> f64 {
    let angle = angle % TAU;
    if angle > PI {
        angle - TAU
    } else if angle < -PI {
        angle + TAU
    } else {
        angle
    }
}

impl ScreenRotation {
    pub fn supported(renderer: &mut GlesRenderer) -> bool {
        renderer.capabilities().contains(&Capability::Blit)
            && Shaders::get(renderer).screen_rotation.is_some()
    }

    pub fn new(
        animation: Animation,
        previous: GlesTexture,
        old: Transform,
        new: Transform,
        interrupted: Option<&Self>,
        locked: bool,
    ) -> Self {
        let delta = shortest((f64::from(new.degrees()) - f64::from(old.degrees())).to_radians());
        let size = previous.size().to_f64();
        let (width, height) = if delta.abs() == PI {
            (size.w, size.h)
        } else {
            (size.h, size.w)
        };
        // An interrupted snapshot contains a tilted, inset desktop. Sample that
        // rectangle, not another full-screen card with the first baked into it.
        let start = interrupted.map_or(
            Pose {
                width: size.w,
                height: size.h,
                angle: 0.,
                radius: 0.,
            },
            |r| r.pose(r.progress()),
        );
        let (sin, cos) = start.angle.sin_cos();
        let previous_uv = [
            (cos * start.width / size.w) as f32,
            (sin * start.width / size.h) as f32,
            (-sin * start.height / size.w) as f32,
            (cos * start.height / size.h) as f32,
        ];
        let travel = shortest(delta + start.angle);
        // Hold a half-turn back through both diagonals instead of zooming twice.
        let pullback = (-travel.cos()).max(0.) * (width.hypot(height) / width.min(height) - 1.);
        Self {
            effect: FramebufferEffect::new(),
            animation,
            previous,
            start,
            target: (width, height),
            travel,
            pullback,
            previous_uv,
            locked,
            live_ready: !locked,
            late_handoff: false,
            live_ready_elapsed: None,
        }
    }

    fn progress(&self) -> f64 {
        let p = self.animation.clamped_value().clamp(0., 1.);
        // Ease only the ends of the arc. Even a linear turn must meet the live
        // framebuffer without a last-frame jump in the projected bounds.
        let edge = p.min(1. - p);
        let ramp = (1. - 10. * edge).max(0.);
        p - (edge * ramp * ramp).copysign(0.5 - p)
    }

    fn pose(&self, p: f64) -> Pose {
        let angle = self.travel * (1. - p);
        let (sin, cos) = angle.sin_cos();
        let (w, h) = self.target;
        let t = p * p * (3. - 2. * p);
        let width = self.start.width + (w - self.start.width) * t;
        let height = self.start.height + (h - self.start.height) * t;
        let lift = 4. * p * (1. - p);
        let clearance = 1. + 0.04 * lift;
        let fit = ((width * cos.abs() + height * sin.abs()) / w)
            .max((height * cos.abs() + width * sin.abs()) / h);
        let divisor = fit.max(1. + self.pullback * lift * (2. - lift)) * clearance;
        Pose {
            width: width / divisor,
            height: height / divisor,
            angle,
            radius: self.start.radius * (1. - t) + (1. - self.start.radius) * lift,
        }
    }

    pub fn advance(&mut self, live_ready: bool) -> bool {
        self.effect.damage();
        if !self.locked {
            return self.animation.is_clamped_done();
        }
        if live_ready && !self.live_ready {
            self.live_ready = true;
            if self.progress() > LIVE_HANDOFF_START {
                self.late_handoff = true;
                self.live_ready_elapsed = Some(self.animation.elapsed());
            }
        }
        if !self.live_ready {
            return false;
        }
        if self.late_handoff {
            let elapsed = self.live_ready_elapsed.map_or(Duration::ZERO, |ready| {
                self.animation.elapsed().saturating_sub(ready)
            });
            if elapsed < LATE_LIVE_FADE {
                return false;
            }
        }
        self.animation.is_clamped_done()
    }

    pub fn render(
        &self,
        backdrop: &SolidColorBuffer,
        scale: f64,
    ) -> Option<FramebufferEffectElement> {
        let p = self.progress();
        let t = if !self.locked {
            ((p - LIVE_HANDOFF_START) / LIVE_HANDOFF_LENGTH).clamp(0., 1.)
        } else if !self.live_ready {
            0.
        } else if self.late_handoff {
            let elapsed = self.live_ready_elapsed.map_or(Duration::ZERO, |ready| {
                self.animation.elapsed().saturating_sub(ready)
            });
            (elapsed.as_secs_f64() / LATE_LIVE_FADE.as_secs_f64()).clamp(0., 1.)
        } else {
            ((p - LIVE_HANDOFF_START) / LIVE_HANDOFF_LENGTH).clamp(0., 1.)
        };
        if p >= 1. && t >= 1. {
            return None;
        }
        let mut elem = self.effect.render(
            None,
            RenderParams {
                geometry: Rectangle::from_size(backdrop.size()),
                subregion: None,
                clip: None,
                scale,
            },
            None,
            0.,
            1.,
        );
        let pose = self.pose(p);
        let (sin, cos) = pose.angle.sin_cos();
        let radius = (18. * scale).min(pose.width.min(pose.height) * 0.08) * pose.radius;
        let handoff = (t * t * (3. - 2. * t)) as f32;
        let backdrop = if self.locked {
            LOCKED_ROTATION_BACKDROP
        } else {
            backdrop.color().components()
        };
        elem.rotation = Some(RotationFrame {
            previous: self.previous.clone(),
            previous_uv: self.previous_uv,
            rotation: (cos as f32, sin as f32),
            shape: [
                pose.width as f32,
                pose.height as f32,
                radius as f32,
                // The interrupted image already has an antialiased edge.
                if self.start.radius > 0. { 1. } else { 0. },
            ],
            handoff,
            backdrop,
        });
        Some(elem)
    }
}

impl RotationFrame {
    pub fn needs_live_frame(&self) -> bool {
        self.handoff > 0.
    }

    pub fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        size: Size<f64, Logical>,
        scale: f32,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        live: Option<GlesTexture>,
    ) -> Result<(), GlesError> {
        let mut textures = HashMap::with_capacity(2);
        if self.needs_live_frame() {
            let Some(texture) = live else {
                return Ok(());
            };
            textures.insert(String::from("current"), texture);
        }
        if self.handoff < 1. {
            textures.insert(String::from("previous"), self.previous.clone());
        }
        let shader = ShaderRenderElement::new(
            ProgramType::ScreenRotation,
            size,
            None,
            scale,
            self.handoff,
            Rc::new([
                Uniform::new("previous_uv", self.previous_uv),
                Uniform::new("rotation", self.rotation),
                Uniform::new("shape", self.shape),
                Uniform::new("backdrop", self.backdrop),
            ]),
            textures,
            Kind::Unspecified,
        );
        RenderElement::<GlesRenderer>::draw(&shader, frame, shader.src(), dst, damage, &[], None)
    }
}
