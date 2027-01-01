//! Puts the layers together on the card.

use crate::layer::{Form, What};
use crate::numbers::{
    Blurred, COLOUR, Raw, SHADOW, View, blurred, once, opened, part, raw, seen, smaller,
};
use crate::rooms::Rooms;
use crate::{Blend, Layer, LayerError, Picture, Place, Shadow, Share};
use wgpu::util::DeviceExt;

/// What is under the lowest layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ground {
    Black,
    /// The result is a picture with transparency, of the form [`Form::Multiplied`].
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
    rest: f32,
}

/// A picture on its way to the target.
struct Draw {
    raw: Raw,
    blend: Blend,
    picture: wgpu::TextureView,
    /// Nothing outside of this part of the target is touched: left, top, width and height.
    to: [f32; 4],
}

/// Puts layers together, for targets of one size and one format. What it needs for blurs it keeps from
/// one picture to the next.
pub struct Composer {
    device: wgpu::Device,
    size: [f32; 2],
    over: wgpu::RenderPipeline,
    add: wgpu::RenderPipeline,
    screen: wgpu::RenderPipeline,
    /// Into a picture that will be blurred.
    fine: wgpu::RenderPipeline,
    spread: wgpu::RenderPipeline,
    layers: wgpu::BindGroupLayout,
    picture: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// For a layer that has no picture.
    empty: wgpu::TextureView,
    /// Two textures each, in which a picture is blurred.
    rooms: Rooms<[wgpu::TextureView; 2]>,
}

impl Composer {
    /// `size` is that of the target, in points. A `format` with "srgb" is refused, because it would
    /// change the numbers on the way.
    pub fn new(
        device: &wgpu::Device,
        size: [u32; 2],
        format: wgpu::TextureFormat,
    ) -> Result<Composer, LayerError> {
        let can = format.guaranteed_format_features(device.features());
        if format.has_srgb_suffix()
            || !can
                .flags
                .contains(wgpu::TextureFormatFeatureFlags::BLENDABLE)
        {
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
        let picture = group("picture", &[(stages, texture)]);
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
                       blend| {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: groups,
                immediate_size: 0,
            });
            let strip = groups.len() == 2;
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
                    compilation_options: Default::default(),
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
        let layer = |format, blend| {
            let groups = [Some(&layers), Some(&picture)];
            program(&module, ["corner", "drawn"], &groups, format, blend)
        };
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
        Ok(Composer {
            size: size.map(|side| side as f32),
            over: layer(format, blend(OneMinusSrcAlpha, OneMinusSrcAlpha)),
            add: layer(format, blend(One, One)),
            screen: layer(format, blend(OneMinusSrc, OneMinusSrcAlpha)),
            fine: layer(FINE, None),
            spread: program(&blur, ["whole", "spread_"], &[Some(&spread)], FINE, None),
            layers,
            picture,
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            empty: empty.create_view(&Default::default()),
            rooms: Rooms::new(),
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

    /// The same for a canvas that is seen through windows, all in one pass. In every window the places of
    /// its layers are those of the canvas. Edges, blurs and shadows are as fine as the points of the
    /// target there. What no window shows is the ground. Where windows lie over each other, the layers of
    /// the last one are drawn over those of the others.
    pub fn draw_windows(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        to: &wgpu::TextureView,
        ground: Ground,
        windows: &[(Window, &[Layer])],
    ) {
        self.rooms.next();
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
                if let Some(shadow) = layer.look.shadow {
                    draws.extend(self.shadow(encoder, &layer, &view, &shadow));
                }
                draws.extend(self.layer(encoder, &layer, &view));
            }
        }
        let clear = match ground {
            Ground::Black => wgpu::Color::BLACK,
            Ground::Nothing => wgpu::Color::TRANSPARENT,
        };
        self.pass(encoder, to, clear, &draws, None);
    }

    fn layer(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        layer: &Layer,
        view: &View,
    ) -> Option<Draw> {
        let mut raw = raw(layer, view, &layer.place)?;
        seen(&layer.place, view.canvas).then_some(())?;
        let mut picture = self.view(&layer.picture);
        let blur = layer.look.blur;
        let grain = smaller(blur, view.finest()).filter(|_| raw.kind != COLOUR);
        if let Some(grain) = grain {
            // The picture alone, then blurred. Its edges, its colours and its share come after that.
            let plain = Layer {
                look: Default::default(),
                share: Share::WHOLE,
                ..layer.clone()
            };
            let made = self.blurred(encoder, &plain, &layer.place, view, blur, grain)?;
            raw.kind = Form::Multiplied as u32;
            raw.show(&made.1);
            picture = made.0;
        }
        Some(Draw {
            raw,
            blend: layer.blend,
            picture,
            to: view.to,
        })
    }

    fn shadow(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        layer: &Layer,
        view: &View,
        shadow: &Shadow,
    ) -> Option<Draw> {
        let Place {
            left,
            top,
            width,
            height,
            turn,
        } = layer.place;
        let around = shadow.blur.max(0.0);
        let place = Place {
            left: left + shadow.right - around,
            top: top + shadow.down - around,
            width: width + 2.0 * around,
            height: height + 2.0 * around,
            turn,
        };
        seen(&place, view.canvas).then_some(())?;
        let place = part(&place, view.canvas, around);
        let mut shape = layer.clone();
        shape.place.left += shadow.right;
        shape.place.top += shadow.down;
        shape.share = Share::WHOLE;
        shape.look = Default::default();
        shape.look.soft = layer.look.soft;
        let grain = smaller(around, view.finest()).unwrap_or(view.finest());
        let (picture, made) = self.blurred(encoder, &shape, &place, view, around, grain)?;
        let whole = Layer {
            look: Default::default(),
            ..layer.clone()
        };
        let mut raw = raw(&whole, view, &place)?;
        let [r, g, b] = shadow.colour;
        raw.kind = SHADOW;
        raw.colour = [r, g, b, 1.0];
        raw.share *= shadow.share.number();
        raw.show(&made);
        Some(Draw {
            raw,
            blend: Blend::Over,
            picture,
            to: view.to,
        })
    }

    /// Draws the `part` of the canvas where a layer is, by itself and without its turn, and blurs it, as
    /// much of it as `view` shows. One point of the result is `grain` points of the canvas.
    fn blurred(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        layer: &Layer,
        part: &Place,
        view: &View,
        blur: f32,
        grain: f32,
    ) -> Option<(wgpu::TextureView, Blurred)> {
        let most = self.device.limits().max_texture_dimension_2d.min(4096) as f32;
        let made = blurred(part, view.canvas, blur, grain, most)?;
        let [width, height] = made.size;
        let begin = [0, 1].map(|side| made.first[side] * made.grain[side]);
        let place = Place {
            left: layer.place.left - part.left - begin[0],
            top: layer.place.top - part.top - begin[1],
            turn: 0.0,
            ..layer.place
        };
        let alone = View {
            canvas: [width * made.grain[0], height * made.grain[1]],
            to: [0.0, 0.0, width, height],
        };
        let raw = raw(layer, &alone, &place)?;
        let picture = self.view(&layer.picture);
        let [a, b] = self.room(made.size.map(|side| side as u32));
        let draw = Draw {
            raw,
            blend: Blend::Over,
            picture,
            to: alone.to,
        };
        let clear = wgpu::Color::TRANSPARENT;
        self.pass(encoder, &a, clear, &[draw], Some(&self.fine));
        if blur > 0.0 {
            let far = made.grain.map(|grain| blur / grain);
            self.spread(encoder, &a, &b, [1.0 / width, 0.0], far[0]);
            self.spread(encoder, &b, &a, [0.0, 1.0 / height], far[1]);
        }
        Some((a, made))
    }

    /// Two free textures of this size.
    fn room(&mut self, size: [u32; 2]) -> [wgpu::TextureView; 2] {
        let [width, height] = size;
        let make = |label| {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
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
        self.rooms.take(size, || ["blur a", "blur b"].map(make))
    }

    fn view(&self, picture: &Picture) -> wgpu::TextureView {
        match &picture.0 {
            What::Colour(_) => self.empty.clone(),
            What::Texture { view, .. } => view.clone(),
        }
    }

    /// Draws into `to`, each layer with its blend, or all with one program.
    fn pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        to: &wgpu::TextureView,
        clear: wgpu::Color,
        draws: &[Draw],
        with: Option<&wgpu::RenderPipeline>,
    ) {
        let groups = (!draws.is_empty()).then(|| {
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
            let (each, which) = once(draws.iter().map(|draw| &draw.picture));
            let picture = |view| {
                let view = wgpu::BindingResource::TextureView(view);
                self.group(&self.picture, &[view])
            };
            let pictures: Vec<_> = each.into_iter().map(picture).collect();
            (layers, pictures, which)
        });
        let mut pass = begin(encoder, to, clear);
        let Some((layers, pictures, which)) = &groups else {
            return;
        };
        pass.set_bind_group(0, layers, &[]);
        for (number, (draw, picture)) in (0..).zip(draws.iter().zip(which)) {
            let [left, top, width, height] = draw.to;
            pass.set_viewport(left, top, width, height, 0.0, 1.0);
            pass.set_pipeline(with.unwrap_or(match draw.blend {
                Blend::Over => &self.over,
                Blend::Add => &self.add,
                Blend::Screen => &self.screen,
            }));
            pass.set_bind_group(1, &pictures[*picture], &[]);
            pass.draw(0..4, number..number + 1);
        }
    }

    fn spread(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        from: &wgpu::TextureView,
        to: &wgpu::TextureView,
        step: [f32; 2],
        far: f32,
    ) {
        let spread = Spread {
            step,
            far,
            rest: 0.0,
        };
        let desc = wgpu::util::BufferInitDescriptor {
            label: Some("spread"),
            contents: bytemuck::bytes_of(&spread),
            usage: wgpu::BufferUsages::UNIFORM,
        };
        let numbers = self.device.create_buffer_init(&desc);
        let group = self.group(
            &self.spread.get_bind_group_layout(0),
            &[
                numbers.as_entire_binding(),
                wgpu::BindingResource::Sampler(&self.sampler),
                wgpu::BindingResource::TextureView(from),
            ],
        );
        let mut pass = begin(encoder, to, wgpu::Color::TRANSPARENT);
        pass.set_pipeline(&self.spread);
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

fn begin<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    to: &wgpu::TextureView,
    clear: wgpu::Color,
) -> wgpu::RenderPass<'a> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: to,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(clear),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    })
}
