use std::sync::Arc;

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement};
use smithay::backend::renderer::gles::{GlesFrame, GlesTexture};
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

    fn framebuffer_effect_padding(&self) -> i32 {
        match self {
            Self::Mock(e) => e.framebuffer_effect_padding(),
            Self::Bg(e) => e.framebuffer_effect_padding(),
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
fn removed_surface_only_invalidates_nearby_blur() {
    let mut headless = Headless::new();
    headless.add_renderer().unwrap();
    headless.with_primary_renderer(|renderer| {
        for (x, expected) in [(20, false), (98, true)] {
            let mut bg = make_effect();
            let mut tracker = OutputDamageTracker::new((1000, 1000), 2.5, Transform::Normal);
            let panel = Rectangle::new((100., 100.).into(), Size::from((200., 200.)));
            let effects = render_effect(&mut bg, renderer, RenderTarget::Output, panel, None, None);
            let (_, _, id, _) = effect_ids(&effects);
            let mut elems: Vec<_> = effects.into_iter().map(TestElement::Bg).collect();
            elems.push(TestElement::Mock(MockElement {
                id: Id::new(),
                commit: CommitCounter::default(),
                geom: Rectangle::new((x as f64, 110.).into(), Size::from((1., 1.))),
                damage: vec![],
            }));
            assert!(damage_frame(&mut tracker, &elems, &id).0);
            assert!(!damage_frame(&mut tracker, &elems, &id).0);
            elems.pop();
            assert_eq!(damage_frame(&mut tracker, &elems, &id).0, expected, "x={x}");
        }
    });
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

        // Frame 2: blur region moves to different quantized ROI tiles.
        // The scissored blur cache is only valid inside its tiles, so this
        // must recapture (falling back to the old draw-only behavior when the
        // optimization is disabled).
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
        let roi_recaptures = blur_roi_enabled();
        if roi_recaptures {
            assert_ne!(
                fb_c2, fb_c0,
                "cross-tile region move must recapture scissored blur"
            );
        } else {
            assert_eq!(
                fb_c2, fb_c0,
                "without ROI scissoring region move must keep capture"
            );
        }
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
        assert_eq!(
            captured, roi_recaptures,
            "region move capture must match ROI invalidation"
        );
        let phys = |p: (i32, i32)| Point::<i32, Physical>::from((p.0 * 5 / 2, p.1 * 5 / 2));
        assert!(
            covers(&damage, phys((200, 200))),
            "old blur region must be damaged: {damage:?}"
        );
        assert!(
            covers(&damage, phys((800, 600))),
            "new blur region must be damaged: {damage:?}"
        );

        // Frame 2b: move within the same 64-logical-pixel ROI tiles.
        // The cached scissored blur stays valid, so capture is reused.
        content_commit.increment();
        let panel_b_same_tile = Rectangle::new((696, 504).into(), Size::from((210, 190)));
        let bg_elems = render_effect(
            &mut bg,
            renderer,
            RenderTarget::Output,
            full,
            Some(vec![panel_b_same_tile]),
            None,
        );
        let (_, extra_c2b, _, fb_c2b) = effect_ids(&bg_elems);
        assert_eq!(fb_c2b, fb_c2, "same-tile move must reuse scissored blur");
        assert_ne!(extra_c2b, extra_c2, "same-tile move must damage draw");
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
        assert!(!captured, "same-tile move must reuse capture");
        let phys = |p: (i32, i32)| Point::<i32, Physical>::from((p.0 * 5 / 2, p.1 * 5 / 2));
        assert!(
            covers(&damage, phys((700, 500))),
            "previous same-tile region must be damaged: {damage:?}"
        );
        assert!(
            covers(&damage, phys((905, 693))),
            "moved same-tile region must be damaged: {damage:?}"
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
        assert_eq!(fb_c3, fb_c2, "noise change must not invalidate capture");
        assert_ne!(extra_c3, extra_c2b, "noise change must damage draw");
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
        assert_eq!(fb_c_clip, fb_c2, "clip change must not invalidate capture");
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
        assert_ne!(fb_c4, fb_c2, "blur config change bumps framebuffer commit");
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

fn roi_test_bg(corner: CornerRadius) -> BackgroundEffect {
    let mut bg = BackgroundEffect::new();
    bg.update_config(niri_config::Blur {
        off: false,
        passes: 3,
        offset: 3.,
        noise: 0.,
        saturation: 1.,
    });
    bg.update_render_elements(corner, nonxray_rule(None), true);
    bg
}

fn fill_roi_test_frame(frame: &mut GlesFrame<'_, '_>, size: Size<i32, Physical>, phase: u32) {
    let p = (phase % 4) as f32;
    let colors = [
        Color32F::new(0.85, 0.1 + 0.15 * p, 0.1, 1.),
        Color32F::new(0.1, 0.75, 0.1 + 0.15 * p, 1.),
        Color32F::new(0.1 + 0.1 * p, 0.15, 0.8, 1.),
        Color32F::new(0.7, 0.7 - 0.1 * p, 0.2, 1.),
        Color32F::new(0.2, 0.6, 0.65, 1.),
        Color32F::new(0.8, 0.3, 0.6, 1.),
    ];
    let w = size.w;
    let h = size.h;
    let rect = |x: i32, y: i32, w: i32, h: i32| {
        Rectangle::<i32, Physical>::new((x, y).into(), Size::from((w.max(1), h.max(1))))
    };
    let bands = [
        rect(0, 0, w / 3, h),
        rect(w / 3, 0, w / 3, h),
        rect(2 * w / 3, 0, w - 2 * w / 3, h),
        rect(0, h / 4, w, h / 5),
        rect(w / 7, h / 2, w / 4, h / 6),
        rect(2 * w / 5, 3 * h / 7, w / 5, h / 5),
    ];
    frame
        .clear(
            Color32F::new(0.05, 0.1, 0.15, 1.),
            &[Rectangle::from_size(size)],
        )
        .unwrap();
    for (r, color) in bands.into_iter().zip(colors) {
        frame.clear(color, &[r]).unwrap();
    }
}

fn render_roi_test_pattern(
    renderer: &mut GlesRenderer,
    size: Size<i32, Physical>,
    phase: u32,
) -> GlesTexture {
    let mut texture = create_texture(renderer, size, Fourcc::Abgr8888).unwrap();
    {
        let mut target = renderer.bind(&mut texture).unwrap();
        let mut frame = renderer
            .render(&mut target, size, Transform::Normal)
            .unwrap();
        fill_roi_test_frame(&mut frame, size, phase);
        let _ = frame.finish().unwrap();
    }
    texture
}

#[allow(clippy::too_many_arguments)]
fn render_roi_test_effect(
    renderer: &mut GlesRenderer,
    bg: &mut BackgroundEffect,
    params: RenderParams,
    phys_size: Size<i32, Physical>,
    phase: u32,
    cache: &mut UserDataMap,
    last_commit: &mut Option<CommitCounter>,
    force_capture: bool,
) -> (GlesTexture, CommitCounter, bool) {
    let dst = params.geometry.to_physical_precise_round(params.scale);
    let elems = {
        let ctx = RenderCtx {
            renderer,
            target: RenderTarget::Output,
            xray: None,
        };
        let mut elems = Vec::new();
        bg.render(ctx, None, params, XrayPos::default(), &mut |e| {
            elems.push(e)
        });
        elems
    };
    let fx = elems
        .iter()
        .find_map(|e| match e {
            BackgroundEffectElement::FramebufferEffect(f) => Some(f),
            _ => None,
        })
        .expect("framebuffer effect");
    let commit = fx.current_commit();
    let captured = *last_commit != Some(commit) || force_capture;

    let mut texture = create_texture(renderer, phys_size, Fourcc::Abgr8888).unwrap();
    {
        let mut target = renderer.bind(&mut texture).unwrap();
        let mut frame = renderer
            .render(&mut target, phys_size, Transform::Normal)
            .unwrap();
        fill_roi_test_frame(&mut frame, phys_size, phase);
        if captured {
            RenderElement::<GlesRenderer>::capture_framebuffer(
                fx,
                &mut frame,
                fx.src(),
                dst,
                cache,
            )
            .unwrap();
        }
        RenderElement::<GlesRenderer>::draw(
            fx,
            &mut frame,
            fx.src(),
            dst,
            &[dst],
            &[],
            Some(&*cache),
        )
        .unwrap();
        let _ = frame.finish().unwrap();
    }
    *last_commit = Some(commit);
    (texture, commit, captured)
}

fn snapshot_roi_test(
    renderer: &mut GlesRenderer,
    texture: &GlesTexture,
    rect: Rectangle<i32, Physical>,
) -> Vec<u8> {
    let region = Rectangle::<i32, Buffer>::new(
        (rect.loc.x, rect.loc.y).into(),
        Size::from((rect.size.w, rect.size.h)),
    );
    let map = renderer
        .copy_texture(texture, region, Fourcc::Abgr8888)
        .unwrap();
    renderer.map_texture(&map).unwrap().to_vec()
}

fn logical_rect_to_physical(rect: Rectangle<i32, Logical>, scale: f64) -> Rectangle<i32, Physical> {
    Rectangle::new(
        (
            (rect.loc.x as f64 * scale).round() as i32,
            (rect.loc.y as f64 * scale).round() as i32,
        )
            .into(),
        Size::from((
            (rect.size.w as f64 * scale).round() as i32,
            (rect.size.h as f64 * scale).round() as i32,
        )),
    )
}

#[test]
fn blur_roi_bounds_quantizes_dual_regions_and_rejects_invalid() {
    let geometry = Rectangle::new((0., 0.).into(), Size::from((1280., 853.)));
    let make_params = |rects: Vec<Rectangle<i32, Logical>>, geometry, scale| RenderParams {
        geometry,
        subregion: Some(TransformedRegion {
            rects: Arc::new(rects),
            scale: Scale::from(1.),
            offset: geometry.loc,
        }),
        clip: None,
        scale,
    };
    let panels = vec![
        Rectangle::new((300, 200).into(), Size::from((90, 60))),
        Rectangle::new((500, 380).into(), Size::from((100, 70))),
    ];
    if !blur_roi_enabled() {
        assert!(blur_roi_bounds(&make_params(panels, geometry, 3.)).is_none());
        return;
    }
    let roi = blur_roi_bounds(&make_params(panels, geometry, 3.)).unwrap();
    assert_eq!(
        roi,
        Rectangle::new((256., 192.).into(), Size::from((384., 320.)))
    );

    let offset_geo = Rectangle::new((13.5, 7.25).into(), Size::from((200., 100.)));
    let outside = vec![Rectangle::new((-100, -100).into(), Size::from((500, 500)))];
    let roi = blur_roi_bounds(&make_params(outside, offset_geo, 3.)).unwrap();
    assert_eq!(roi, offset_geo);

    let empty_params = RenderParams {
        geometry,
        subregion: Some(TransformedRegion {
            rects: Arc::new(Vec::new()),
            scale: Scale::from(1.),
            offset: geometry.loc,
        }),
        clip: None,
        scale: 3.,
    };
    assert!(blur_roi_bounds(&empty_params).is_none());
    let no_sub = RenderParams {
        geometry,
        subregion: None,
        clip: None,
        scale: 3.,
    };
    assert!(blur_roi_bounds(&no_sub).is_none());
    let zero_geo = RenderParams {
        geometry: Rectangle::new((0., 0.).into(), Size::from((0., 100.))),
        ..no_sub
    };
    assert!(blur_roi_bounds(&zero_geo).is_none());
}

#[test]
fn nonxray_roi_blur_matches_full_reference_at_3x_odd_output() {
    let mut headless = Headless::new();
    headless.add_renderer().unwrap();
    headless.with_primary_renderer(|renderer| {
        let scale = 3.0;
        let phys_size = Size::<i32, Physical>::from((3840, 2559));
        let geometry = Rectangle::new((0., 0.).into(), Size::from((1280., 853.)));
        let corner = CornerRadius::from(6.0);
        let clip_rect = Rectangle::new((210.5, 160.25).into(), Size::from((739.75, 280.5)));

        let params = |rects: Option<Vec<Rectangle<i32, Logical>>>| RenderParams {
            geometry,
            subregion: rects.map(|rects| TransformedRegion {
                rects: Arc::new(rects),
                scale: Scale::from(1.),
                offset: geometry.loc,
            }),
            clip: Some((clip_rect, CornerRadius::default())),
            scale,
        };

        let panel_a = Rectangle::new((300, 200).into(), Size::from((90, 60)));
        let panel_b = Rectangle::new((500, 380).into(), Size::from((100, 70)));
        let gap = Rectangle::new((420, 290).into(), Size::from((60, 60)));
        // Cross-tile target region (tiles x 640..960, y 192..512).
        let panel_c = Rectangle::new((640, 220).into(), Size::from((80, 50)));
        let panel_d = Rectangle::new((820, 420).into(), Size::from((90, 60)));
        // Same-tile move for panel_c (still ending in tile column 10 and row 3/4).
        let panel_c2 = Rectangle::new((650, 230).into(), Size::from((80, 50)));

        let mut bg = roi_test_bg(corner);
        let mut cache = UserDataMap::new();
        let mut last_commit = None;

        // Frame 1: two disjoint regions with a gap at 3× odd 3840×2559.
        let (opt_a, commit_a, captured_a) = render_roi_test_effect(
            renderer,
            &mut bg,
            params(Some(vec![panel_a, panel_b])),
            phys_size,
            0,
            &mut cache,
            &mut last_commit,
            false,
        );
        assert!(captured_a, "first frame must capture");

        let mut ref_bg = roi_test_bg(corner);
        let mut ref_cache = UserDataMap::new();
        let mut ref_commit = None;
        let (ref0, _, ref_captured) = render_roi_test_effect(
            renderer,
            &mut ref_bg,
            params(None),
            phys_size,
            0,
            &mut ref_cache,
            &mut ref_commit,
            false,
        );
        assert!(ref_captured);
        for panel in [panel_a, panel_b] {
            let rect = logical_rect_to_physical(panel, scale);
            assert_eq!(
                snapshot_roi_test(renderer, &opt_a, rect),
                snapshot_roi_test(renderer, &ref0, rect),
                "frame 1 panel {panel:?} must match full blur"
            );
        }
        let gap_rect = logical_rect_to_physical(gap, scale);
        let raw0 = render_roi_test_pattern(renderer, phys_size, 0);
        assert_eq!(
            snapshot_roi_test(renderer, &opt_a, gap_rect),
            snapshot_roi_test(renderer, &raw0, gap_rect),
            "gap between blur regions must stay unblurred"
        );
        drop(raw0);
        drop(opt_a);

        // Frame 2: move both regions to different ROI tiles -> must recapture.
        let (opt_b, commit_b, captured_b) = render_roi_test_effect(
            renderer,
            &mut bg,
            params(Some(vec![panel_c, panel_d])),
            phys_size,
            0,
            &mut cache,
            &mut last_commit,
            false,
        );
        if blur_roi_enabled() {
            assert!(captured_b, "cross-tile move must recapture");
            assert_ne!(commit_b, commit_a, "cross-tile move must bump commit");
        } else {
            assert!(!captured_b, "opt-out move must reuse full capture");
            assert_eq!(commit_b, commit_a, "opt-out move must keep commit");
        }
        for panel in [panel_c, panel_d] {
            let rect = logical_rect_to_physical(panel, scale);
            assert_eq!(
                snapshot_roi_test(renderer, &opt_b, rect),
                snapshot_roi_test(renderer, &ref0, rect),
                "frame 2 panel {panel:?} must match full blur"
            );
        }
        drop(opt_b);

        // Frame 2b: move within the same ROI tiles -> capture is reused.
        let (opt_c, commit_c, captured_c) = render_roi_test_effect(
            renderer,
            &mut bg,
            params(Some(vec![panel_c2, panel_d])),
            phys_size,
            0,
            &mut cache,
            &mut last_commit,
            false,
        );
        assert!(!captured_c, "same-tile move must reuse capture");
        assert_eq!(commit_c, commit_b, "same-tile move must keep commit");
        for panel in [panel_c2, panel_d] {
            let rect = logical_rect_to_physical(panel, scale);
            assert_eq!(
                snapshot_roi_test(renderer, &opt_c, rect),
                snapshot_roi_test(renderer, &ref0, rect),
                "frame 2b panel {panel:?} must match full blur"
            );
        }
        drop(opt_c);
        drop(ref0);
        drop(ref_bg);

        // Frame 3: background changes below the same cached ROI.
        let (opt_d, commit_d, captured_d) = render_roi_test_effect(
            renderer,
            &mut bg,
            params(Some(vec![panel_c2, panel_d])),
            phys_size,
            1,
            &mut cache,
            &mut last_commit,
            true,
        );
        assert!(captured_d, "background change must recapture");
        assert_eq!(commit_d, commit_c, "background change keeps draw commit");

        let mut ref_bg1 = roi_test_bg(corner);
        let mut ref_cache1 = UserDataMap::new();
        let mut ref_commit1 = None;
        let (ref1, _, _) = render_roi_test_effect(
            renderer,
            &mut ref_bg1,
            params(None),
            phys_size,
            1,
            &mut ref_cache1,
            &mut ref_commit1,
            false,
        );
        for panel in [panel_c2, panel_d] {
            let rect = logical_rect_to_physical(panel, scale);
            assert_eq!(
                snapshot_roi_test(renderer, &opt_d, rect),
                snapshot_roi_test(renderer, &ref1, rect),
                "frame 3 panel {panel:?} must match full blur after background change"
            );
        }
        let raw1 = render_roi_test_pattern(renderer, phys_size, 1);
        assert_eq!(
            snapshot_roi_test(renderer, &opt_d, gap_rect),
            snapshot_roi_test(renderer, &raw1, gap_rect),
            "gap must remain unblurred after background change"
        );
        drop(raw1);
        drop(opt_d);
        drop(ref1);
    });
}

#[test]
fn compact_layer_blur_keeps_surface_sized_cache_across_moves() {
    let surface = Rectangle::new((0., 0.).into(), Size::from((600., 360.)));
    let first = Arc::new(vec![Rectangle::new(
        (20, 60).into(),
        Size::from((560, 274)),
    )]);
    let moved = Arc::new(vec![Rectangle::new(
        (20, 140).into(),
        Size::from((560, 274)),
    )]);
    let a = render_params_for_tile(
        surface,
        2.5,
        false,
        false,
        Some(first),
        surface,
        Scale::from(1.),
    )
    .unwrap();
    let b = render_params_for_tile(
        surface,
        2.5,
        false,
        false,
        Some(moved),
        surface,
        Scale::from(1.),
    )
    .unwrap();
    if blur_roi_enabled() {
        assert_eq!(a.geometry, surface);
        assert_eq!(b.geometry, surface);
        assert_eq!(blur_roi_bounds(&a), Some(surface));
        assert_eq!(blur_roi_bounds(&b), Some(surface));
    }
}

#[test]
fn layer_blur_region_shrinks_effect_geometry() {
    let geometry = Rectangle::new((0., 0.).into(), Size::from((1280., 853.)));
    let rects = Arc::new(vec![
        Rectangle::new((54, 528).into(), Size::from((373, 325))),
        Rectangle::new((840, 528).into(), Size::from((373, 325))),
    ]);
    let params = render_params_for_tile(
        geometry,
        3.,
        false,
        false,
        Some(rects.clone()),
        geometry,
        Scale::from(1.),
    )
    .unwrap();
    assert_eq!(params.clip, None);
    if blur_roi_enabled() {
        assert_eq!(
            params.geometry,
            Rectangle::new((0., 512.).into(), Size::from((1216., 341.)))
        );
    } else {
        assert_eq!(
            params.geometry,
            Rectangle::new((54., 528.).into(), Size::from((1159., 325.)))
        );
    }

    // Moving within the same 64 logical pixel tiles keeps the cached effect
    // geometry, so the ROI and framebuffer cache remain valid.
    let moved_rects = Arc::new(vec![
        Rectangle::new((56, 530).into(), Size::from((373, 325))),
        Rectangle::new((842, 530).into(), Size::from((373, 325))),
    ]);
    let moved = render_params_for_tile(
        geometry,
        3.,
        false,
        false,
        Some(moved_rects),
        geometry,
        Scale::from(1.),
    )
    .unwrap();
    if blur_roi_enabled() {
        assert_eq!(moved.geometry, params.geometry);
    } else {
        assert_ne!(moved.geometry, params.geometry);
    }

    let clipped = render_params_for_tile(
        geometry,
        3.,
        true,
        false,
        Some(rects),
        geometry,
        Scale::from(1.),
    )
    .unwrap();
    assert!(clipped.clip.is_some());
    assert_eq!(clipped.geometry, geometry);
}
