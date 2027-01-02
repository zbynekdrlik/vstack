//! Puts the layers together on the card.

use crate::layer::What;
use crate::numbers::{
    Blurred, COLOUR, Grid, Raw, SHADOW, View, along_sides, around, blurred, coarse, duller,
    falling, once, opened, part, raw, reach, reached, seen, shining, smaller, steps,
};
use crate::rooms::Rooms;
use crate::{Blend, Layer, LayerError, Look, Picture, Place, Shadow, Share};
use wgpu::util::DeviceExt;

/// What is under the lowest layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ground {
    Black,
    /// The result is a picture with transparency, of the form
    /// [`Form::Drawn`](crate::Form::Drawn). The target needs a format that has it.
    Nothing,
}

/// A part of the canvas and the part of the target in which it is shown, each as left, top, width and
/// height. The scale across need not be that down.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Window {
    /// Of the canvas, in its points.
    pub from: [f32; 4],
    /// Of the target. Its edges are rounded to whole points. What lies outside of the target is cut off.
    pub to: [f32; 4],
}

/// Blurred pictures are mixed finer than the eye sees, or they have steps.
const FINE: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Spread {
    step: [f32; 2],
    far: f32,
    wide: f32,
}

/// A picture on its way to the target.
struct Draw {
    raw: Raw,
    blend: Blend,
    picture: wgpu::TextureView,
    mask: wgpu::TextureView,
    glow: wgpu::TextureView,
    /// Nothing outside of this part of the target is touched: left, top, width and height.
    to: [f32; 4],
}

/// How the points of a picture are spread.
#[derive(Clone, Copy)]
enum How {
    /// So far; 0 is not at all.
    Blur(f32),
    Coarse(Grid),
}

/// How a picture is made that is needed on the way.
struct Way {
    spread: How,
    /// One point of it is so many points of the canvas.
    grain: f32,
    /// So far beside what is seen it is needed too.
    beside: f32,
    /// Only what shines.
    is_light: bool,
}

/// A picture that was made on the way, and where it lies.
struct Made {
    picture: wgpu::TextureView,
    at: Blurred,
}

/// The draws of one or more passes, as the card takes them.
struct Bound {
    layers: wgpu::BindGroup,
    pictures: Vec<wgpu::BindGroup>,
    /// Which of the pictures each draw has.
    which: Vec<usize>,
}

/// A program for the layers that is wanted.
#[derive(Clone, Copy)]
struct Wanted<'a> {
    fragment: &'static str,
    groups: &'a [Option<&'a wgpu::BindGroupLayout>],
    format: wgpu::TextureFormat,
    blend: Option<wgpu::BlendState>,
    /// Its points come from elsewhere in its picture.
    moves: bool,
}

/// How a layer comes over what is there, each way with a program.
struct Blends {
    over: wgpu::RenderPipeline,
    add: wgpu::RenderPipeline,
    screen: wgpu::RenderPipeline,
    /// For the modes that read what is under them.
    reading: wgpu::RenderPipeline,
}

/// Puts layers together, for targets of one size and one format. The textures that it needs on the way it
/// keeps from one picture to the next.
pub struct Composer {
    device: wgpu::Device,
    size: [f32; 2],
    format: wgpu::TextureFormat,
    /// For the layers whose points stay where they are, and for the others.
    blends: [Blends; 2],
    /// For what was made on its way to the target by a mode that reads what is under it.
    through: wgpu::RenderPipeline,
    /// Into a picture that will be blurred: a layer, or what shines of it.
    fine: wgpu::RenderPipeline,
    shining: wgpu::RenderPipeline,
    spread: wgpu::RenderPipeline,
    /// The two halves of a coarse picture.
    coarse: [wgpu::RenderPipeline; 2],
    layers: wgpu::BindGroupLayout,
    picture: wgpu::BindGroupLayout,
    under: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// For a layer that has no picture.
    empty: wgpu::TextureView,
    /// Textures in which a picture is blurred.
    rooms: Rooms<wgpu::TextureView>,
    /// What is drawn here before it goes to the target, and a copy of it that can be read.
    grounds: Rooms<[wgpu::Texture; 2]>,
}

impl Composer {
    /// `size` is that of the target, in points. A `format` with "srgb" is refused, because it would
    /// change the numbers on the way. The programs of the card are made in threads, so an error there goes to the
    /// handler of the device and not into an error scope of the caller.
    pub fn new(
        device: &wgpu::Device,
        size: [u32; 2],
        format: wgpu::TextureFormat,
    ) -> Result<Composer, LayerError> {
        let known = device.features().contains(format.required_features());
        let can = format.guaranteed_format_features(device.features());
        let drawn = wgpu::TextureUsages::RENDER_ATTACHMENT;
        let mixed = wgpu::TextureFormatFeatureFlags::BLENDABLE;
        let fits = known && can.allowed_usages.contains(drawn) && can.flags.contains(mixed);
        if format.has_srgb_suffix() || !fits {
            return Err(LayerError::Format(format));
        }
        let stages = wgpu::ShaderStages::FRAGMENT;
        let sampler = wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering);
        let buffer = |ty| wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let texture = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let group = |label, entries: &[(wgpu::ShaderStages, wgpu::BindingType)]| {
            let entry = |(binding, &(visibility, ty)): (usize, &_)| wgpu::BindGroupLayoutEntry {
                binding: binding as u32,
                visibility,
                ty,
                count: None,
            };
            let entries: Vec<_> = entries.iter().enumerate().map(entry).collect();
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(label),
                entries: &entries,
            })
        };
        let both = stages.union(wgpu::ShaderStages::VERTEX);
        let stored = buffer(wgpu::BufferBindingType::Storage { read_only: true });
        let layers = group("layers", &[(both, stored), (stages, sampler)]);
        let picture = group("picture", &[(stages, texture); 3]);
        // It is read point by point, so it can be of a format that cannot be filtered.
        let plain = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let under = group("under", &[(stages, plain)]);
        let number = buffer(wgpu::BufferBindingType::Uniform);
        let spread = group(
            "spread",
            &[(stages, number), (stages, sampler), (stages, texture)],
        );

        let module = device.create_shader_module(wgpu::include_wgsl!("layers.wgsl"));
        let blur = device.create_shader_module(wgpu::include_wgsl!("blur.wgsl"));
        let program = |module: &wgpu::ShaderModule,
                       [vertex, fragment]: [&str; 2],
                       groups: &[Option<&wgpu::BindGroupLayout>],
                       format,
                       blend,
                       constants: &[(&str, f64)]| {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: groups,
                immediate_size: 0,
            });
            let strip = vertex == "corner";
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(fragment),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module,
                    entry_point: Some(vertex),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState {
                    topology: match strip {
                        true => wgpu::PrimitiveTopology::TriangleStrip,
                        false => wgpu::PrimitiveTopology::TriangleList,
                    },
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module,
                    entry_point: Some(fragment),
                    compilation_options: wgpu::PipelineCompilationOptions {
                        constants,
                        ..Default::default()
                    },
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let reading = [Some(&layers), Some(&picture), Some(&under)];
        let through = [None, None, Some(&under)];
        let lit = [Some(&layers), Some(&picture)];
        let sum = |dst_factor| wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor,
            operation: wgpu::BlendOperation::Add,
        };
        let blend = |colour, alpha| {
            Some(wgpu::BlendState {
                color: sum(colour),
                alpha: sum(alpha),
            })
        };
        use wgpu::BlendFactor::{One, OneMinusSrc, OneMinusSrcAlpha};
        let covers = blend(OneMinusSrcAlpha, OneMinusSrcAlpha);
        let empty = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("no picture"),
            size: Default::default(),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let make = |one: Wanted| {
            let constants = [("MOVES", f64::from(u8::from(one.moves)))];
            let stages = ["corner", one.fragment];
            program(
                &module, stages, one.groups, one.format, one.blend, &constants,
            )
        };
        let over = Wanted {
            fragment: "drawn",
            groups: &lit,
            format,
            blend: covers,
            moves: false,
        };
        let reading = Wanted {
            fragment: "reading",
            groups: &reading,
            ..over
        };
        let shining = Wanted {
            fragment: "shining",
            format: FINE,
            blend: None,
            ..over
        };
        let ways = [blend(One, One), blend(OneMinusSrc, OneMinusSrcAlpha)];
        let [add, screen] = ways.map(|blend| Wanted { blend, ..over });
        let fine = Wanted {
            format: FINE,
            ..over
        };
        let moving = |one| Wanted { moves: true, ..one };
        // A card takes long for each of these. Direct3D does so only once for all with the same code, but not when
        // they are asked for at the same time, so those come second.
        let different = [over, moving(over), reading, moving(reading), shining];
        let alike = [add, screen, moving(add), moving(screen), fine];
        let [over, moving_over, reading, moving_reading, shining] = at_once(make, different);
        let [add, screen, moving_add, moving_screen, fine] = at_once(make, alike);
        let still = Blends {
            over,
            add,
            screen,
            reading,
        };
        let moving = Blends {
            over: moving_over,
            add: moving_add,
            screen: moving_screen,
            reading: moving_reading,
        };
        Ok(Composer {
            size: size.map(|side| side as f32),
            format,
            blends: [still, moving],
            through: program(&module, ["whole", "through"], &through, format, None, &[]),
            fine,
            shining,
            spread: program(
                &blur,
                ["whole", "spread_"],
                &[Some(&spread)],
                FINE,
                None,
                &[],
            ),
            coarse: ["coarse_across", "coarse_down"]
                .map(|half| program(&blur, ["whole", half], &[Some(&spread)], FINE, None, &[])),
            layers,
            picture,
            under,
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            empty: empty.create_view(&Default::default()),
            rooms: Rooms::new(),
            grounds: Rooms::new(),
            device: device.clone(),
        })
    }

    /// Writes the work for one picture into `encoder`. `to` is all of a texture with the size and the
    /// format of this composer, and the canvas is as large. The first layer is the lowest. One that
    /// cannot be seen costs nothing.
    pub fn draw(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        to: &wgpu::TextureView,
        ground: Ground,
        layers: &[Layer],
    ) {
        let [width, height] = self.size;
        let all = [0.0, 0.0, width, height];
        let window = Window { from: all, to: all };
        self.draw_windows(encoder, to, ground, &[(window, layers)]);
    }

    /// The same for a canvas that is seen through windows, all of them together. In every window the
    /// places of its layers are those of the canvas. Edges, blurs and shadows are as fine as the points
    /// of the target there. What no window shows is the ground. Where windows lie over each other, the
    /// layers of the last one are drawn over those of the others.
    pub fn draw_windows(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        to: &wgpu::TextureView,
        ground: Ground,
        windows: &[(Window, &[Layer])],
    ) {
        self.rooms.next();
        self.grounds.next();
        let mut draws = Vec::new();
        for (window, layers) in windows {
            let Some(Window { from, to }) = opened(window, self.size) else {
                continue;
            };
            let [left, top, width, height] = from;
            let view = View {
                canvas: [width, height],
                to,
            };
            for layer in layers.iter() {
                let mut layer = layer.clone();
                layer.place.left -= left;
                layer.place.top -= top;
                let first = falling(layer.look.shadow);
                let second = falling(layer.look.second_shadow);
                if let Some(second) = second {
                    draws.extend(self.shadow(encoder, &layer, &view, &second, first.as_ref()));
                }
                if let Some(first) = first {
                    draws.extend(self.shadow(encoder, &layer, &view, &first, None));
                }
                draws.extend(self.layer(encoder, &layer, &view));
            }
        }
        let clear = match ground {
            Ground::Black => wgpu::Color::BLACK,
            Ground::Nothing => wgpu::Color::TRANSPARENT,
        };
        match draws.iter().any(|draw| draw.blend.reads()) {
            false => self.pass(encoder, to, clear, &draws),
            true => self.in_turns(encoder, to, clear, &draws),
        }
    }

    fn layer(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        layer: &Layer,
        view: &View,
    ) -> Option<Draw> {
        let mut raw = raw(layer, view, &layer.place)?;
        let bloom = shining(&layer.look);
        let spills = layer.look.spills;
        // Nothing is spread in a colour that ends at its edges.
        let has_points = raw.kind != COLOUR || spills;
        let grid = coarse(&layer.look).filter(|_| has_points);
        let blur = layer.look.blur;
        let blurred = smaller(blur, view.finest()).filter(|_| has_points);
        let size = [layer.place.width, layer.place.height];
        let beside = reach(&layer.look, size) + bloom.map_or(0.0, |bloom| bloom.blur);
        let beyond = match spills {
            true => {
                let after = blurred.map_or(0.0, |_| blur) + bloom.map_or(0.0, |bloom| bloom.blur);
                // As far again as it is coarse: the points there count as nothing, those beyond the picture not at all.
                let far = grid.map_or(0.0, |grid| grid.far());
                // The points of a picture that is made lie on those of the target then, as they do without spilling.
                let finest = view.finest();
                ((far + far.max(after)) / finest).ceil() * finest
            }
            false => 0.0,
        };
        let place = around(&layer.place, beyond);
        seen(&place, view.canvas).then_some(())?;
        raw.spill(beyond);
        let mut picture = self.view(&layer.picture);
        // The picture alone, then coarse, then blurred. Its edges, its colours and its share come after that.
        // What is dark is clear before that.
        let mut plain = alone(layer, Look::default());
        let mut made = None;
        let ways = [
            grid.map(|grid| Way {
                spread: How::Coarse(grid),
                grain: view.finest(),
                beside: beside + blurred.map_or(0.0, |_| blur),
                is_light: false,
            }),
            blurred.map(|grain| Way {
                spread: How::Blur(blur),
                grain,
                beside,
                is_light: false,
            }),
        ];
        for way in ways.iter().flatten() {
            let one = self.made(encoder, &plain, &place, view, way, made.as_ref())?;
            plain.place = place;
            raw.show(&one.at);
            picture = one.picture.clone();
            made = Some(one);
        }
        let mut glow = self.empty.clone();
        if let Some(bloom) = bloom {
            let most = raw.coarsest();
            let light = self.light(encoder, layer, &place, view, most, made.as_ref())?;
            raw.shine(&light.at, bloom.share);
            glow = light.picture;
        }
        Some(Draw {
            raw,
            blend: layer.blend,
            picture,
            mask: self.masking(layer),
            glow,
            to: view.to,
        })
    }

    /// The light of a layer in the `part` of the canvas where it can go, of its blurred picture when it has one.
    /// `most` points of the canvas can become one without leaving out any of that picture.
    fn light(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        layer: &Layer,
        part: &Place,
        view: &View,
        most: f32,
        of: Option<&Made>,
    ) -> Option<Made> {
        let bloom = shining(&layer.look)?;
        // With its own colours. The vignette takes from it later, with the layer.
        let look = Look {
            vignette: None,
            shadow: None,
            ..layer.look
        };
        let reach = reach(&look, [layer.place.width, layer.place.height]);
        let mut layer = alone(layer, look);
        if of.is_some() {
            layer.place = *part;
        }
        let wanted = duller(bloom.blur, view.finest());
        let mut finer = None;
        for grain in steps(wanted, most, view.finest()) {
            let way = Way {
                spread: How::Blur(0.0),
                grain,
                beside: bloom.blur + reach,
                is_light: true,
            };
            let one = self.made(encoder, &layer, part, view, &way, finer.as_ref().or(of))?;
            finer = Some(one);
            // That is light already, and all of it shines.
            layer = alone(&layer, Look::default());
            layer.place = *part;
        }
        let way = Way {
            spread: How::Blur(bloom.blur),
            grain: wanted,
            beside: reach,
            is_light: true,
        };
        self.made(encoder, &layer, part, view, &way, finer.as_ref().or(of))
    }

    /// The shadow of a layer, or of it together with its `first` one.
    fn shadow(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        layer: &Layer,
        view: &View,
        shadow: &Shadow,
        first: Option<&Shadow>,
    ) -> Option<Draw> {
        let blur = shadow.blur;
        let mut shape = layer.clone();
        shape.place.left += shadow.right;
        shape.place.top += shadow.down;
        shape.share = Share::WHOLE;
        shape.look = Look {
            soft: layer.look.soft,
            clear: layer.look.clear,
            vignette: layer.look.vignette,
            // It is drawn with its layer before that is turned.
            shadow: first.map(|first| along_sides(first, layer.place.turn)),
            ..Look::default()
        };
        // So far on every side, whichever way the first one lies.
        let beside = first.map_or(0.0, |one| one.blur + one.right.hypot(one.down));
        let place = around(&shape.place, blur + beside);
        seen(&place, view.canvas).then_some(())?;
        let place = part(&place, view.canvas, blur);
        let grain = smaller(blur, view.finest()).unwrap_or(view.finest());
        let way = Way {
            spread: How::Blur(blur),
            grain,
            beside: 0.0,
            is_light: false,
        };
        let made = self.made(encoder, &shape, &place, view, &way, None)?;
        // What the picture covers is in the blurred one already, and so is the mask.
        let whole = Layer {
            look: Default::default(),
            mask: None,
            ..layer.clone()
        };
        let mut raw = raw(&whole, view, &place)?;
        let [r, g, b] = shadow.colour;
        raw.show(&made.at);
        raw.kind = SHADOW;
        raw.colour = [r, g, b, 1.0];
        raw.share *= shadow.share.number();
        Some(Draw {
            raw,
            blend: Blend::Over,
            picture: made.picture,
            mask: self.empty.clone(),
            glow: self.empty.clone(),
            to: view.to,
        })
    }

    /// Draws the `part` of the canvas where a layer is, by itself and without its turn, and blurs it, as
    /// much of it as `view` shows. In place of its own picture the layer can have one that was made of it. Its first
    /// shadow is drawn under it.
    fn made(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        layer: &Layer,
        part: &Place,
        view: &View,
        way: &Way,
        of: Option<&Made>,
    ) -> Option<Made> {
        let most = self.device.limits().max_texture_dimension_2d.min(4096) as f32;
        let far = match way.spread {
            How::Blur(blur) => blur,
            How::Coarse(grid) => grid.far(),
        };
        let at = blurred(part, view.canvas, far + way.beside, way.grain, most)?;
        let [width, height] = at.size;
        let start = [0, 1].map(|side| at.first[side] * at.grain[side]);
        let place = Place {
            left: layer.place.left - part.left - start[0],
            top: layer.place.top - part.top - start[1],
            turn: 0.0,
            ..layer.place
        };
        let alone = View {
            canvas: [width * at.grain[0], height * at.grain[1]],
            to: [0.0, 0.0, width, height],
        };
        let mut raw = raw(layer, &alone, &place)?;
        let mut picture = self.view(&layer.picture);
        if let Some(of) = of {
            raw.show(&of.at);
            picture = of.picture.clone();
        }
        let size = at.size.map(|side| side as u32);
        let room = self.room(size);
        let first = layer.look.shadow.and_then(|first| {
            let layer = Layer {
                place,
                ..layer.clone()
            };
            self.shadow(encoder, &layer, &alone, &first, None)
        });
        let own = Draw {
            raw,
            blend: Blend::Over,
            picture,
            mask: self.masking(layer),
            glow: self.empty.clone(),
            to: alone.to,
        };
        let draws: Vec<Draw> = first.into_iter().chain([own]).collect();
        let program = match way.is_light {
            true => &self.shining,
            false => &self.fine,
        };
        let bound = self.bound(&draws);
        let mut pass = begin(encoder, &room, Some(wgpu::Color::TRANSPARENT));
        // What moves its points does that when it is drawn into the target.
        self.drawn(&mut pass, &bound, &draws, 0..draws.len(), |_| program);
        drop(pass);
        if far > 0.0 {
            let other = self.room(size);
            let (programs, step, far, wide) = match way.spread {
                How::Blur(blur) => {
                    let far = at.grain.map(|grain| blur / grain);
                    ([&self.spread; 2], [1.0; 2], far, [0.0; 2])
                }
                How::Coarse(grid) => {
                    let step = at.grain.map(|grain| grid.step / grain);
                    (self.coarse.each_ref(), step, grid.count, grid.wide)
                }
            };
            let spread = |side: usize| {
                let mut way = [0.0; 2];
                way[side] = step[side] / at.size[side];
                Spread {
                    step: way,
                    far: far[side],
                    wide: wide[side],
                }
            };
            self.spread(encoder, programs[0], &room, &other, spread(0));
            self.spread(encoder, programs[1], &other, &room, spread(1));
        }
        Some(Made { picture: room, at })
    }

    /// A free texture of this size.
    fn room(&mut self, size: [u32; 2]) -> wgpu::TextureView {
        let [width, height] = size;
        let make = || {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("blur"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FINE,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    .union(wgpu::TextureUsages::TEXTURE_BINDING),
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            texture.create_view(&Default::default())
        };
        self.rooms.take(size, make)
    }

    fn view(&self, picture: &Picture) -> wgpu::TextureView {
        match &picture.0 {
            What::Colour(_) => self.empty.clone(),
            What::Texture { view, .. } => view.clone(),
        }
    }

    fn masking(&self, layer: &Layer) -> wgpu::TextureView {
        (layer.mask.as_ref()).map_or(self.empty.clone(), |mask| self.view(&mask.picture))
    }

    /// Draws all of it into `to`, in one pass.
    fn pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        to: &wgpu::TextureView,
        clear: wgpu::Color,
        draws: &[Draw],
    ) {
        let bound = self.bound(draws);
        let mut pass = begin(encoder, to, Some(clear));
        self.drawn(&mut pass, &bound, draws, 0..draws.len(), |draw| {
            self.program(draw)
        });
    }

    /// The same where a layer has to know what is under it. Nobody can read what he draws into, so it is
    /// drawn into a texture of our own, and before each of those layers what is there is copied.
    fn in_turns(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        to: &wgpu::TextureView,
        clear: wgpu::Color,
        draws: &[Draw],
    ) {
        let [own, copy] = self.ground();
        let view = own.create_view(&Default::default());
        let read = self.read(&copy);
        let bound = self.bound(draws);
        drop(begin(encoder, &view, Some(clear)));
        let mut first = 0;
        for turn in draws.chunk_by(|_, next| !next.blend.reads()) {
            if turn[0].blend.reads() {
                copied(encoder, &own, &copy, reached(&turn[0].raw, turn[0].to));
            }
            let mut pass = begin(encoder, &view, None);
            pass.set_bind_group(2, &read, &[]);
            let numbers = first..first + turn.len();
            self.drawn(&mut pass, &bound, draws, numbers, |draw| self.program(draw));
            first += turn.len();
        }
        let mut pass = begin(encoder, to, Some(clear));
        pass.set_pipeline(&self.through);
        pass.set_bind_group(2, &self.read(&own), &[]);
        pass.draw(0..3, 0..1);
    }

    fn program(&self, draw: &Draw) -> &wgpu::RenderPipeline {
        let blends = &self.blends[usize::from(draw.raw.moves())];
        match draw.blend {
            blend if blend.reads() => &blends.reading,
            Blend::Add => &blends.add,
            Blend::Screen => &blends.screen,
            _ => &blends.over,
        }
    }

    /// Two textures as the target.
    fn ground(&mut self) -> [wgpu::Texture; 2] {
        let [width, height] = self.size.map(|side| side as u32);
        use wgpu::TextureUsages as Usage;
        let make = |(label, usage)| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.format,
                usage: Usage::TEXTURE_BINDING.union(usage),
                view_formats: &[],
                texture_binding_view_dimension: None,
            })
        };
        let both = [
            ("ground", Usage::RENDER_ATTACHMENT.union(Usage::COPY_SRC)),
            ("under", Usage::COPY_DST),
        ];
        self.grounds.take([width, height], || both.map(make))
    }

    fn read(&self, texture: &wgpu::Texture) -> wgpu::BindGroup {
        let view = texture.create_view(&Default::default());
        self.group(&self.under, &[wgpu::BindingResource::TextureView(&view)])
    }

    /// The numbers and the pictures of these draws; `None` when there are none.
    fn bound(&self, draws: &[Draw]) -> Option<Bound> {
        (!draws.is_empty()).then(|| {
            let raw: Vec<Raw> = draws.iter().map(|draw| draw.raw).collect();
            let desc = wgpu::util::BufferInitDescriptor {
                label: Some("layers"),
                contents: bytemuck::cast_slice(&raw),
                usage: wgpu::BufferUsages::STORAGE,
            };
            let numbers = self.device.create_buffer_init(&desc);
            let layers = self.group(
                &self.layers,
                &[
                    numbers.as_entire_binding(),
                    wgpu::BindingResource::Sampler(&self.sampler),
                ],
            );
            let (each, which) = once(
                draws
                    .iter()
                    .map(|draw| [&draw.picture, &draw.mask, &draw.glow]),
            );
            let pictures = |views: [&_; 3]| {
                self.group(
                    &self.picture,
                    &views.map(wgpu::BindingResource::TextureView),
                )
            };
            Bound {
                layers,
                pictures: each.into_iter().map(pictures).collect(),
                which,
            }
        })
    }

    /// Draws those of `draws` with these `numbers`, each with its `program`.
    fn drawn<'a>(
        &self,
        pass: &mut wgpu::RenderPass,
        bound: &Option<Bound>,
        draws: &[Draw],
        numbers: std::ops::Range<usize>,
        program: impl Fn(&Draw) -> &'a wgpu::RenderPipeline,
    ) {
        let Some(bound) = bound else {
            return;
        };
        pass.set_bind_group(0, &bound.layers, &[]);
        for at in numbers {
            let (draw, number) = (&draws[at], at as u32);
            let [left, top, width, height] = draw.to;
            pass.set_viewport(left, top, width, height, 0.0, 1.0);
            pass.set_pipeline(program(draw));
            pass.set_bind_group(1, &bound.pictures[bound.which[at]], &[]);
            pass.draw(0..4, number..number + 1);
        }
    }

    fn spread(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        program: &wgpu::RenderPipeline,
        from: &wgpu::TextureView,
        to: &wgpu::TextureView,
        spread: Spread,
    ) {
        let desc = wgpu::util::BufferInitDescriptor {
            label: Some("spread"),
            contents: bytemuck::bytes_of(&spread),
            usage: wgpu::BufferUsages::UNIFORM,
        };
        let numbers = self.device.create_buffer_init(&desc);
        let group = self.group(
            &program.get_bind_group_layout(0),
            &[
                numbers.as_entire_binding(),
                wgpu::BindingResource::Sampler(&self.sampler),
                wgpu::BindingResource::TextureView(from),
            ],
        );
        let mut pass = begin(encoder, to, Some(wgpu::Color::TRANSPARENT));
        pass.set_pipeline(program);
        pass.set_bind_group(0, &group, &[]);
        pass.draw(0..3, 0..1);
    }

    fn group(
        &self,
        layout: &wgpu::BindGroupLayout,
        resources: &[wgpu::BindingResource],
    ) -> wgpu::BindGroup {
        let entries: Vec<_> = (0..)
            .zip(resources)
            .map(|(binding, resource)| wgpu::BindGroupEntry {
                binding,
                resource: resource.clone(),
            })
            .collect();
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout,
            entries: &entries,
        })
    }
}

/// Makes all of them at the same time, each in a thread.
fn at_once<const N: usize>(
    make: impl Fn(Wanted) -> wgpu::RenderPipeline + Sync,
    wanted: [Wanted; N],
) -> [wgpu::RenderPipeline; N] {
    let make = &make;
    std::thread::scope(|threads| {
        wanted
            .map(|one| threads.spawn(move || make(one)))
            .map(|thread| {
                thread
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
    })
}

/// A layer whole and without its mask, with another look. Only what becomes clear is the same.
fn alone(layer: &Layer, look: Look) -> Layer {
    Layer {
        look: Look {
            clear: layer.look.clear,
            ..look
        },
        share: Share::WHOLE,
        mask: None,
        ..layer.clone()
    }
}

/// Copies a part of one texture to the same place of the other: left, top, width and height.
fn copied(
    encoder: &mut wgpu::CommandEncoder,
    from: &wgpu::Texture,
    to: &wgpu::Texture,
    part: Option<[u32; 4]>,
) {
    let Some([x, y, width, height]) = part else {
        return;
    };
    let place = |texture| wgpu::TexelCopyTextureInfo {
        texture,
        mip_level: 0,
        origin: wgpu::Origin3d { x, y, z: 0 },
        aspect: wgpu::TextureAspect::All,
    };
    let size = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    encoder.copy_texture_to_texture(place(from), place(to), size);
}

/// A pass that begins with one colour, or with what is there.
fn begin<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    to: &wgpu::TextureView,
    clear: Option<wgpu::Color>,
) -> wgpu::RenderPass<'a> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: to,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: clear.map_or(wgpu::LoadOp::Load, wgpu::LoadOp::Clear),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    })
}
