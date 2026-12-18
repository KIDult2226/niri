use std::sync::Arc;

use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions};
use smithay::backend::renderer::{Bind as _, Color32F, ExportMem as _, Frame as _, Renderer as _};
use smithay::utils::user_data::UserDataMap;
use smithay::utils::{Buffer, Physical, Size, Transform};

use super::*;
use crate::backend::Headless;
use crate::render_helpers::xray::Xray;
use crate::render_helpers::{copy_framebuffer, create_texture};

#[derive(Debug)]
struct MockElement {
    id: Id,
    commit: CommitCounter,
    geom: Rectangle<f64, Logical>,
    damage: Vec<Rectangle<i32, Logical>>,
}

impl Element for MockElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        Rectangle::from_size(self.geom.size.to_buffer(1., Transform::Normal))
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.geom.to_physical_precise_round(scale)
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        if commit != Some(self.current_commit()) {
            self.damage
                .iter()
                .map(|d| d.to_physical_precise_round(scale))
                .collect()
        } else {
            DamageSet::default()
        }
    }
}

#[derive(Debug)]
enum TestElement {
    Mock(MockElement),
    Bg(BackgroundEffectElement),
}

impl Element for TestElement {
    fn id(&self) -> &Id {
        match self {
            Self::Mock(e) => e.id(),
            Self::Bg(e) => e.id(),
        }
    }

    fn current_commit(&self) -> CommitCounter {
        match self {
            Self::Mock(e) => e.current_commit(),
            Self::Bg(e) => e.current_commit(),
        }
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        match self {
            Self::Mock(e) => e.src(),
            Self::Bg(e) => e.src(),
        }
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        match self {
            Self::Mock(e) => e.geometry(scale),
            Self::Bg(e) => e.geometry(scale),
        }
    }

    fn transform(&self) -> Transform {
        match self {
            Self::Mock(e) => e.transform(),
            Self::Bg(e) => e.transform(),
        }
    }

    fn alpha(&self) -> f32 {
        match self {
            Self::Mock(e) => e.alpha(),
            Self::Bg(e) => e.alpha(),
        }
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        match self {
            Self::Mock(e) => e.damage_since(scale, commit),
            Self::Bg(e) => e.damage_since(scale, commit),
        }
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        match self {
            Self::Mock(e) => e.opaque_regions(scale),
            Self::Bg(e) => e.opaque_regions(scale),
        }
    }

    fn kind(&self) -> Kind {
        match self {
            Self::Mock(e) => e.kind(),
            Self::Bg(e) => e.kind(),
        }
    }

    fn is_framebuffer_effect(&self) -> bool {
        match self {
            Self::Mock(e) => e.is_framebuffer_effect(),
            Self::Bg(e) => e.is_framebuffer_effect(),
        }
    }
}

fn blur_config() -> niri_config::Blur {
    niri_config::Blur {
        off: false,
        passes: 3,
        offset: 3.,
        noise: 0.01,
        saturation: 1.,
    }
}

fn nonxray_rule(noise: Option<f64>) -> niri_config::BackgroundEffect {
    niri_config::BackgroundEffect {
        xray: Some(false),
        blur: None,
        noise,
        saturation: None,
    }
}

fn make_effect() -> BackgroundEffect {
    let mut bg = BackgroundEffect::new();
    bg.update_config(blur_config());
    bg.update_render_elements(CornerRadius::default(), nonxray_rule(None), true);
    bg
}

fn render_effect(
    bg: &mut BackgroundEffect,
    renderer: &mut GlesRenderer,
    target: RenderTarget,
    geometry: Rectangle<f64, Logical>,
    subregion: Option<Vec<Rectangle<i32, Logical>>>,
    clip: Option<(Rectangle<f64, Logical>, CornerRadius)>,
) -> Vec<BackgroundEffectElement> {
    let params = RenderParams {
        geometry,
        subregion: subregion.map(|rects| TransformedRegion {
            rects: Arc::new(rects),
            scale: Scale::from(1.),
            offset: geometry.loc,
        }),
        clip,
        scale: 2.5,
    };
    let ctx = RenderCtx {
        renderer,
        target,
        xray: None,
    };
    let mut elems = Vec::new();
    bg.render(ctx, None, params, XrayPos::default(), &mut |e| {
        elems.push(e)
    });
    elems
}

fn effect_ids(elems: &[BackgroundEffectElement]) -> (Id, CommitCounter, Id, CommitCounter) {
    let mut extra = None;
    let mut fb = None;
    for elem in elems {
        match elem {
            BackgroundEffectElement::ExtraDamage(e) => {
                extra = Some((e.id().clone(), e.current_commit()));
            }
            BackgroundEffectElement::FramebufferEffect(e) => {
                fb = Some((e.id().clone(), e.current_commit()));
            }
            BackgroundEffectElement::Xray(_) => {}
        }
    }
    let (extra_id, extra_commit) = extra.expect("extra damage element");
    let (fb_id, fb_commit) = fb.expect("framebuffer effect element");
    (extra_id, extra_commit, fb_id, fb_commit)
}

fn build_elements(
    content: MockElement,
    bg: Vec<BackgroundEffectElement>,
    lower: MockElement,
) -> Vec<TestElement> {
    let mut elems = vec![TestElement::Mock(content)];
    elems.extend(bg.into_iter().map(TestElement::Bg));
    elems.push(TestElement::Mock(lower));
    elems
}

fn damage_frame(
    tracker: &mut OutputDamageTracker,
    elems: &[TestElement],
    fb_id: &Id,
) -> (bool, Vec<Rectangle<i32, Physical>>) {
    let (damage, states) = tracker.damage_output(1, elems).unwrap();
    let captured = states
        .element_render_state(fb_id.clone())
        .is_some_and(|s| s.needs_capture);
    let damage = damage.cloned().unwrap_or_default();
    let _ = states;
    (captured, damage)
}

fn covers(damage: &[Rectangle<i32, Physical>], p: Point<i32, Physical>) -> bool {
    damage
        .iter()
        .any(|r| Rectangle::from_size(r.size).contains(p - r.loc))
}

#[test]
fn nonxray_cache_reuses_capture_for_scroll_region_and_draw_changes() {
    let mut headless = Headless::new();
    headless.add_renderer().unwrap();
    headless.with_primary_renderer(|renderer| {
        let mut bg = make_effect();
        let mut tracker = OutputDamageTracker::new((3840, 2560), 2.5, Transform::Normal);

        let full = Rectangle::new((0., 0.).into(), Size::from((1536., 1024.)));
        let panel_a = Rectangle::new((100, 100).into(), Size::from((200, 200)));
        let panel_b = Rectangle::new((700, 500).into(), Size::from((200, 200)));
        let content_id = Id::new();
        let lower_id = Id::new();
        let mut content_commit = CommitCounter::default();
        let mut lower_commit = CommitCounter::default();
        let content_damage = vec![Rectangle::new((10, 10).into(), Size::from((8, 8)))];

        // Frame 0: first appearance captures.
        let bg_elems = render_effect(
            &mut bg,
            renderer,
            RenderTarget::Output,
            full,
            Some(vec![panel_a]),
            None,
        );
        let (_extra_id, extra_c0, fb_id, fb_c0) = effect_ids(&bg_elems);
        let elems = build_elements(
            MockElement {
                id: content_id.clone(),
                commit: content_commit,
                geom: full,
                damage: content_damage.clone(),
            },
            bg_elems,
            MockElement {
                id: lower_id.clone(),
                commit: lower_commit,
                geom: full,
                damage: vec![],
            },
        );
        let (captured, _) = damage_frame(&mut tracker, &elems, &fb_id);
        assert!(captured, "first frame should capture");

        // Frame 1: content above scrolls; client re-publishes an identical blur region.
        content_commit.increment();
        let bg_elems = render_effect(
            &mut bg,
            renderer,
            RenderTarget::Output,
            full,
            Some(vec![panel_a]),
            None,
        );
        let (_, extra_c1, _, fb_c1) = effect_ids(&bg_elems);
        assert_eq!(
            fb_c1, fb_c0,
            "identical region must keep framebuffer commit"
        );
        assert_eq!(extra_c1, extra_c0, "identical region must not damage");
        let elems = build_elements(
            MockElement {
                id: content_id.clone(),
                commit: content_commit,
                geom: full,
                damage: content_damage.clone(),
            },
            bg_elems,
            MockElement {
                id: lower_id.clone(),
                commit: lower_commit,
                geom: full,
                damage: vec![],
            },
        );
        let (captured, damage) = damage_frame(&mut tracker, &elems, &fb_id);
        assert!(
            !captured,
            "content above and identical region must reuse capture"
        );
        assert!(!damage.is_empty(), "content damage still redraws");

        // Frame 2: blur region moves (draw-only change); cached full-geometry blur is reused.
        content_commit.increment();
        let bg_elems = render_effect(
            &mut bg,
            renderer,
            RenderTarget::Output,
            full,
            Some(vec![panel_b]),
            None,
        );
        let (_, extra_c2, _, fb_c2) = effect_ids(&bg_elems);
        assert_eq!(fb_c2, fb_c0, "region move must not invalidate capture");
        assert_ne!(extra_c2, extra_c1, "region move must damage draw");
        let elems = build_elements(
            MockElement {
                id: content_id.clone(),
                commit: content_commit,
                geom: full,
                damage: content_damage.clone(),
            },
            bg_elems,
            MockElement {
                id: lower_id.clone(),
                commit: lower_commit,
                geom: full,
                damage: vec![],
            },
        );
        let (captured, damage) = damage_frame(&mut tracker, &elems, &fb_id);
        assert!(!captured, "region move must reuse capture");
        let phys = |p: (i32, i32)| Point::<i32, Physical>::from((p.0 * 5 / 2, p.1 * 5 / 2));
        assert!(
            covers(&damage, phys((200, 200))),
            "old blur region must be damaged: {damage:?}"
        );
        assert!(
            covers(&damage, phys((800, 600))),
            "new blur region must be damaged: {damage:?}"
        );

        // Frame 3: draw-only option change (noise override) must not recapture.
        content_commit.increment();
        bg.update_render_elements(CornerRadius::default(), nonxray_rule(Some(0.05)), true);
        let bg_elems = render_effect(
            &mut bg,
            renderer,
            RenderTarget::Output,
            full,
            Some(vec![panel_b]),
            None,
        );
        let (_, extra_c3, _, fb_c3) = effect_ids(&bg_elems);
        assert_eq!(fb_c3, fb_c0, "noise change must not invalidate capture");
        assert_ne!(extra_c3, extra_c2, "noise change must damage draw");
        let elems = build_elements(
            MockElement {
                id: content_id.clone(),
                commit: content_commit,
                geom: full,
                damage: content_damage.clone(),
            },
            bg_elems,
            MockElement {
                id: lower_id.clone(),
                commit: lower_commit,
                geom: full,
                damage: vec![],
            },
        );
        let (captured, _) = damage_frame(&mut tracker, &elems, &fb_id);
        assert!(!captured, "noise change must reuse capture");

        // Frame 3b: clip-only change (e.g. corner radius/clip geometry) must not recapture.
        let clip_rect = Rectangle::new(Point::new(700., 500.), Size::from((200., 200.)));
        let bg_elems = render_effect(
            &mut bg,
            renderer,
            RenderTarget::Output,
            full,
            Some(vec![panel_b]),
            Some((clip_rect, CornerRadius::default())),
        );
        let (_, extra_c_clip, _, fb_c_clip) = effect_ids(&bg_elems);
        assert_eq!(fb_c_clip, fb_c0, "clip change must not invalidate capture");
        assert_ne!(extra_c_clip, extra_c3, "clip change must damage draw");
        let elems = build_elements(
            MockElement {
                id: content_id.clone(),
                commit: content_commit,
                geom: full,
                damage: content_damage.clone(),
            },
            bg_elems,
            MockElement {
                id: lower_id.clone(),
                commit: lower_commit,
                geom: full,
                damage: vec![],
            },
        );
        let (captured, damage) = damage_frame(&mut tracker, &elems, &fb_id);
        assert!(!captured, "clip change must reuse capture");
        let phys = |p: (i32, i32)| Point::<i32, Physical>::from((p.0 * 5 / 2, p.1 * 5 / 2));
        assert!(
            covers(&damage, phys((800, 600))),
            "clipped blur region must be damaged: {damage:?}"
        );

        // Capture input change (blur passes) invalidates.
        bg.update_config(niri_config::Blur {
            passes: 4,
            ..blur_config()
        });
        let bg_elems = render_effect(
            &mut bg,
            renderer,
            RenderTarget::Output,
            full,
            Some(vec![panel_b]),
            None,
        );
        let (_, _, _, fb_c4) = effect_ids(&bg_elems);
        assert_ne!(fb_c4, fb_c0, "blur config change bumps framebuffer commit");
        let elems = build_elements(
            MockElement {
                id: content_id.clone(),
                commit: content_commit,
                geom: full,
                damage: content_damage.clone(),
            },
            bg_elems,
            MockElement {
                id: lower_id.clone(),
                commit: lower_commit,
                geom: full,
                damage: vec![],
            },
        );
        let (captured, _) = damage_frame(&mut tracker, &elems, &fb_id);
        assert!(captured, "capture input change must recapture");

        // Frame 6: frame renders without changes -> capture reused again.
        content_commit.increment();
        let bg_elems = render_effect(
            &mut bg,
            renderer,
            RenderTarget::Output,
            full,
            Some(vec![panel_b]),
            None,
        );
        let elems = build_elements(
            MockElement {
                id: content_id.clone(),
                commit: content_commit,
                geom: full,
                damage: content_damage.clone(),
            },
            bg_elems,
            MockElement {
                id: lower_id.clone(),
                commit: lower_commit,
                geom: full,
                damage: vec![],
            },
        );
        let (captured, _) = damage_frame(&mut tracker, &elems, &fb_id);
        assert!(!captured, "stable frame after recapture must reuse");

        // Frame 7: lower scene under the blur changes -> must recapture (no stale cache).
        content_commit.increment();
        lower_commit.increment();
        let bg_elems = render_effect(
            &mut bg,
            renderer,
            RenderTarget::Output,
            full,
            Some(vec![panel_b]),
            None,
        );
        let elems = build_elements(
            MockElement {
                id: content_id.clone(),
                commit: content_commit,
                geom: full,
                damage: content_damage.clone(),
            },
            bg_elems,
            MockElement {
                id: lower_id.clone(),
                commit: lower_commit,
                geom: full,
                damage: vec![panel_b],
            },
        );
        let (captured, _) = damage_frame(&mut tracker, &elems, &fb_id);
        assert!(captured, "damage below the effect must still recapture");
    });
}

#[test]
fn nonxray_cached_blur_draws_correctly_after_region_move_without_capture() {
    let mut headless = Headless::new();
    headless.add_renderer().unwrap();
    headless.with_primary_renderer(|renderer| {
        let size = (128, 96);
        let full_size: Size<i32, Physical> = size.into();
        let full = Rectangle::from_size(full_size);
        let geometry = full.to_f64().to_logical(1.);
        let format = smithay::backend::allocator::Fourcc::Abgr8888;

        let mut bg = BackgroundEffect::new();
        bg.update_config(niri_config::Blur {
            passes: 2,
            offset: 1.5,
            noise: 0.,
            saturation: 1.,
            off: false,
        });
        bg.update_render_elements(CornerRadius::default(), nonxray_rule(None), true);

        let region_a = vec![Rectangle::new((8, 8).into(), Size::from((32, 32)))];
        let region_b = vec![Rectangle::new((24, 48).into(), Size::from((32, 32)))];

        let render_into = |renderer: &mut GlesRenderer,
                           bg: &mut BackgroundEffect,
                           subregion: Vec<Rectangle<i32, Logical>>,
                           capture: bool,
                           cache: &UserDataMap|
         -> Vec<u8> {
            let mut texture = create_texture(renderer, full_size, format).unwrap();
            let mut target = renderer.bind(&mut texture).unwrap();
            let elems = render_effect(
                bg,
                renderer,
                RenderTarget::Output,
                geometry,
                Some(subregion),
                None,
            );
            let fx = elems
                .iter()
                .find_map(|e| match e {
                    BackgroundEffectElement::FramebufferEffect(f) => Some(f),
                    _ => None,
                })
                .unwrap();

            {
                let mut frame = renderer
                    .render(&mut target, full_size, Transform::Normal)
                    .unwrap();
                frame.clear(Color32F::new(0., 0., 1., 1.), &[full]).unwrap();
                let left = Rectangle::from_size((40, size.1).into());
                frame.clear(Color32F::new(1., 0., 0., 1.), &[left]).unwrap();
                if capture {
                    RenderElement::<GlesRenderer>::capture_framebuffer(
                        fx,
                        &mut frame,
                        fx.src(),
                        full,
                        cache,
                    )
                    .unwrap();
                }
                RenderElement::<GlesRenderer>::draw(
                    fx,
                    &mut frame,
                    fx.src(),
                    full,
                    &[full],
                    &[],
                    Some(cache),
                )
                .unwrap();
                let _ = frame.finish().unwrap();
            }
            let map = copy_framebuffer(renderer, &target, format).unwrap();
            renderer.map_texture(&map).unwrap().to_vec()
        };

        let cache = UserDataMap::new();
        let img_a = render_into(renderer, &mut bg, region_a, true, &cache);
        let img_b_reused = render_into(renderer, &mut bg, region_b.clone(), false, &cache);

        let mut fresh = BackgroundEffect::new();
        fresh.update_config(niri_config::Blur {
            passes: 2,
            offset: 1.5,
            noise: 0.,
            saturation: 1.,
            off: false,
        });
        fresh.update_render_elements(CornerRadius::default(), nonxray_rule(None), true);
        let img_b_fresh = render_into(renderer, &mut fresh, region_b, true, &UserDataMap::new());
        assert_ne!(
            img_a, img_b_reused,
            "moving the mask must move the blurred edge"
        );
        assert_eq!(img_b_fresh.len(), img_b_reused.len());
        let mut max_diff = 0i32;
        let mut differing = 0usize;
        for (a, b) in img_b_reused.iter().zip(img_b_fresh.iter()) {
            let d = (*a as i32 - *b as i32).abs();
            max_diff = max_diff.max(d);
            if d > 1 {
                differing += 1;
            }
        }
        assert!(
            differing == 0 && max_diff <= 1,
            "reused blur draw differed from fresh: max {max_diff}, >1 lsb bytes {differing}"
        );
    });
}

#[test]
fn xray_draw_damage_tracks_region_changes() {
    let mut headless = Headless::new();
    headless.add_renderer().unwrap();
    headless.with_primary_renderer(|renderer| {
        let xray = Xray::new();
        for target in 0..RenderTarget::COUNT {
            xray.background[target]
                .borrow_mut()
                .update_size((3840, 2560).into(), Scale::from(2.5));
            xray.backdrop[target]
                .borrow_mut()
                .update_size((3840, 2560).into(), Scale::from(2.5));
        }

        let mut bg = BackgroundEffect::new();
        bg.update_config(blur_config());
        bg.update_render_elements(
            CornerRadius::default(),
            niri_config::BackgroundEffect {
                xray: Some(true),
                blur: None,
                noise: None,
                saturation: None,
            },
            true,
        );

        let full = Rectangle::new((0., 0.).into(), Size::from((1536., 1024.)));
        let params = |rects: Vec<Rectangle<i32, Logical>>| RenderParams {
            geometry: full,
            subregion: Some(TransformedRegion {
                rects: Arc::new(rects),
                scale: Scale::from(1.),
                offset: full.loc,
            }),
            clip: None,
            scale: 2.5,
        };

        let mut render = |bg: &mut BackgroundEffect, params: RenderParams| {
            let ctx = RenderCtx {
                renderer,
                target: RenderTarget::Output,
                xray: Some(&xray),
            };
            let mut elems = Vec::new();
            bg.render(ctx, None, params, XrayPos::default(), &mut |e| {
                elems.push(e)
            });
            let mut extra_commit = None;
            for elem in &elems {
                if let BackgroundEffectElement::ExtraDamage(e) = elem {
                    extra_commit = Some(e.current_commit());
                }
            }
            extra_commit.expect("xray extra damage")
        };

        let panel_a = vec![Rectangle::new((100, 100).into(), Size::from((200, 200)))];
        let panel_b = vec![Rectangle::new((700, 500).into(), Size::from((200, 200)))];

        let c0 = render(&mut bg, params(panel_a.clone()));
        let c1 = render(&mut bg, params(panel_a));
        assert_eq!(c0, c1, "identical xray params must not damage");
        let c2 = render(&mut bg, params(panel_b));
        assert_ne!(c2, c1, "changed xray region must damage draw");
    });
}
