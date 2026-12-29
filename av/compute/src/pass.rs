use std::io::Cursor;

use ash::vk;

use crate::kit::Object;
use crate::{Card, Error, Image, Job, Kit};

/// One compute shader with what it works on, for every place a picture can have on the card.
pub struct Pass {
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    sets: Vec<vk::DescriptorSet>,
}

/// What a shader has at one of its bindings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bound {
    /// The whole buffer. It was made with `STORAGE_BUFFER`.
    Buffer(vk::Buffer),
    /// The whole image, in the layout `GENERAL`.
    Image(vk::ImageView),
}

impl From<vk::Buffer> for Bound {
    fn from(buffer: vk::Buffer) -> Self {
        Self::Buffer(buffer)
    }
}

impl From<Image> for Bound {
    fn from(image: Image) -> Self {
        Self::Image(image.view)
    }
}

/// The two kinds of them.
const KINDS: [vk::DescriptorType; 2] = [
    vk::DescriptorType::STORAGE_BUFFER,
    vk::DescriptorType::STORAGE_IMAGE,
];

impl Bound {
    fn kind(self) -> vk::DescriptorType {
        match self {
            Self::Buffer(_) => vk::DescriptorType::STORAGE_BUFFER,
            Self::Image(_) => vk::DescriptorType::STORAGE_IMAGE,
        }
    }
}

impl Pass {
    /// `places` holds what the shader works on in every place, in the order of its bindings.
    /// `settings` is the size of its settings (push constants) in bytes, 0 when it has none.
    ///
    /// # Safety
    ///
    /// - `spirv` is a valid compute shader for Vulkan 1.3 whose entry is called `main`. Its bindings
    ///   are those of `places`, all in group 0, its settings are not longer than `settings`, and it
    ///   uses no feature that was not turned on.
    /// - The buffers and images are of the card of `kit` and live for as long as the pass is
    ///   recorded.
    /// - The buffers were made with `STORAGE_BUFFER` and are not longer than
    ///   `max_storage_buffer_range` of [`Card::limits`].
    pub unsafe fn new<B: Into<Bound> + Copy, const N: usize>(
        kit: &mut Kit,
        spirv: &[u8],
        settings: u32,
        places: &[[B; N]],
    ) -> Result<Self, Error> {
        let words = ash::util::read_spv(&mut Cursor::new(spirv))
            .map_err(|_| Error::Wrong("a shader that is not SPIR-V"))?;
        let places: Vec<[Bound; N]> = places.iter().map(|bound| bound.map(Into::into)).collect();
        let kinds = kinds(&places)?;
        check(&kinds, settings, kit.card().limits())?;

        let bindings: [_; N] = std::array::from_fn(|i| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(i as u32)
                .descriptor_type(kinds[i])
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE)
        });
        let info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
        // SAFETY: `info` and what it points to live through the call; the same holds for every
        // `info` below.
        let set_layout =
            unsafe { (kit.card().device()).create_descriptor_set_layout(&info, None)? };
        kit.keep(Object::DescriptorSetLayout(set_layout));

        let set_layouts = [set_layout];
        let range = vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::COMPUTE)
            .size(settings);
        let ranges: &[_] = if settings == 0 { &[] } else { &[range] };
        let info = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(&set_layouts)
            .push_constant_ranges(ranges);
        // SAFETY: as above; the set layout is of this device.
        let layout = unsafe { (kit.card().device()).create_pipeline_layout(&info, None)? };
        kit.keep(Object::PipelineLayout(layout));

        // SAFETY: the caller answers for the shader, and the layout is as it says.
        let pipeline = unsafe { pipeline(kit.card(), &words, layout)? };
        kit.keep(Object::Pipeline(pipeline));

        // SAFETY: the caller answers for the buffers and images.
        let sets = unsafe { sets(kit, set_layout, &kinds, &places)? };
        Ok(Self {
            layout,
            pipeline,
            sets,
        })
    }

    /// Records the shader for one place, with so many groups of its items across and down.
    ///
    /// # Safety
    ///
    /// - The job is being recorded on the card this pass was made on, and its kit is there.
    /// - `settings` has the size that was given to `new`.
    /// - The images of the place are in `GENERAL`, and what the shader reads was made visible for
    ///   it.
    /// - The card can do so many groups.
    pub unsafe fn record(&self, job: &Job, place: usize, settings: &[u8], groups: [u32; 2]) {
        let compute = vk::PipelineBindPoint::COMPUTE;
        let (device, commands) = (job.card().device(), job.commands());
        // SAFETY: the pipeline, its layout and the sets were made for each other; the caller
        // answers for the rest.
        unsafe {
            device.cmd_bind_pipeline(commands, compute, self.pipeline);
            let sets = [self.sets[place]];
            device.cmd_bind_descriptor_sets(commands, compute, self.layout, 0, &sets, &[]);
            if !settings.is_empty() {
                let stage = vk::ShaderStageFlags::COMPUTE;
                device.cmd_push_constants(commands, self.layout, stage, 0, settings);
            }
            device.cmd_dispatch(commands, groups[0], groups[1], 1);
        }
    }
}

/// The kinds of the bindings. They have to be the same in every place.
fn kinds<const N: usize>(places: &[[Bound; N]]) -> Result<[vk::DescriptorType; N], Error> {
    let first = places.first().filter(|_| N > 0);
    let kinds = first
        .ok_or(Error::Wrong("a pass that works on nothing"))?
        .map(Bound::kind);
    if places.iter().any(|place| place.map(Bound::kind) != kinds) {
        return Err(Error::Wrong("a pass whose places are not alike"));
    }
    Ok(kinds)
}

/// Whether the card has shaders with so much. A driver does not say it.
fn check(
    kinds: &[vk::DescriptorType],
    settings: u32,
    limits: &vk::PhysicalDeviceLimits,
) -> Result<(), Error> {
    if !settings.is_multiple_of(4) {
        return Err(Error::Wrong("settings that are not a multiple of 4 bytes"));
    }
    if settings > limits.max_push_constants_size {
        return Err(Error::Unsupported("settings so long"));
    }
    let [buffers, images] = KINDS.map(|kind| count(kinds, kind));
    if buffers > limits.max_per_stage_descriptor_storage_buffers
        || images > limits.max_per_stage_descriptor_storage_images
    {
        return Err(Error::Unsupported(
            "so many buffers or images in one shader",
        ));
    }
    Ok(())
}

fn count(kinds: &[vk::DescriptorType], kind: vk::DescriptorType) -> u32 {
    kinds.iter().filter(|other| **other == kind).count() as u32
}

/// What the shader works on, one set for every place.
///
/// # Safety
///
/// The buffers and images are of the card of `kit`.
unsafe fn sets<const N: usize>(
    kit: &mut Kit,
    layout: vk::DescriptorSetLayout,
    kinds: &[vk::DescriptorType; N],
    places: &[[Bound; N]],
) -> Result<Vec<vk::DescriptorSet>, Error> {
    let count_all = places.len() as u32;
    let sizes = KINDS.map(|kind| {
        vk::DescriptorPoolSize::default()
            .ty(kind)
            .descriptor_count(count_all * count(kinds, kind))
    });
    // Vulkan takes no size of 0.
    let sizes: Vec<_> = (sizes.into_iter())
        .filter(|size| size.descriptor_count > 0)
        .collect();
    let info = vk::DescriptorPoolCreateInfo::default()
        .max_sets(count_all)
        .pool_sizes(&sizes);
    // SAFETY: `info` and what it points to live through the call; the same holds below.
    let pool = unsafe { (kit.card().device()).create_descriptor_pool(&info, None)? };
    kit.keep(Object::DescriptorPool(pool));

    let layouts = vec![layout; places.len()];
    let info = vk::DescriptorSetAllocateInfo::default()
        .descriptor_pool(pool)
        .set_layouts(&layouts);
    // SAFETY: as above; only this thread knows the pool.
    let sets = unsafe { (kit.card().device()).allocate_descriptor_sets(&info)? };
    for (set, place) in sets.iter().zip(places) {
        for (i, bound) in place.iter().enumerate() {
            let write = vk::WriteDescriptorSet::default()
                .dst_set(*set)
                .dst_binding(i as u32)
                .descriptor_type(bound.kind());
            let whole = vk::DescriptorBufferInfo::default().range(vk::WHOLE_SIZE);
            let general = vk::DescriptorImageInfo::default().image_layout(vk::ImageLayout::GENERAL);
            let (buffer, image);
            let write = match *bound {
                Bound::Buffer(it) => {
                    buffer = [whole.buffer(it)];
                    write.buffer_info(&buffer)
                }
                Bound::Image(it) => {
                    image = [general.image_view(it)];
                    write.image_info(&image)
                }
            };
            // SAFETY: the set is of this device, and no commands use it yet; the caller answers for
            // the rest.
            unsafe { (kit.card().device()).update_descriptor_sets(&[write], &[]) };
        }
    }
    Ok(sets)
}

/// # Safety
///
/// `words` is a valid shader for this layout, and that is of this card.
unsafe fn pipeline(
    card: &Card,
    words: &[u32],
    layout: vk::PipelineLayout,
) -> Result<vk::Pipeline, Error> {
    let info = vk::ShaderModuleCreateInfo::default().code(words);
    // SAFETY: the caller answers for the shader.
    let module = unsafe { card.device().create_shader_module(&info, None)? };
    let stage = vk::PipelineShaderStageCreateInfo::default()
        .stage(vk::ShaderStageFlags::COMPUTE)
        .module(module)
        .name(c"main");
    let info = vk::ComputePipelineCreateInfo::default()
        .stage(stage)
        .layout(layout);
    // SAFETY: the module and the layout are of this device. The module is not needed once the
    // pipeline exists.
    unsafe {
        let cache = vk::PipelineCache::null();
        let made = (card.device()).create_compute_pipelines(cache, &[info], None);
        card.device().destroy_shader_module(module, None);
        match made {
            Ok(pipelines) => Ok(pipelines[0]),
            Err((_, error)) => Err(error.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUFFER: Bound = Bound::Buffer(vk::Buffer::null());
    const IMAGE: Bound = Bound::Image(vk::ImageView::null());

    #[test]
    fn every_place_has_the_same_kinds() {
        let [buffer, image] = KINDS;
        assert_eq!(kinds(&[[BUFFER, IMAGE]; 2]).unwrap(), [buffer, image]);
        let wrong = |places: &[[Bound; 2]]| matches!(kinds(places), Err(Error::Wrong(_)));
        assert!(wrong(&[[BUFFER, IMAGE], [IMAGE, BUFFER]]));
        assert!(wrong(&[]));
        assert!(matches!(kinds(&[[]; 2]), Err(Error::Wrong(_))));
    }

    #[test]
    fn a_shader_with_more_than_the_card_has_is_refused() {
        let limits = vk::PhysicalDeviceLimits {
            max_push_constants_size: 128,
            max_per_stage_descriptor_storage_buffers: 2,
            max_per_stage_descriptor_storage_images: 1,
            ..Default::default()
        };
        let [buffer, image] = KINDS;
        let checked = |kinds: &[_], settings| check(kinds, settings, &limits);
        assert!(checked(&[buffer, image, buffer], 128).is_ok());
        assert!(checked(&[buffer], 0).is_ok());
        let unsupported =
            |kinds: &[_], settings| matches!(checked(kinds, settings), Err(Error::Unsupported(_)));
        assert!(unsupported(&[buffer], 132));
        assert!(unsupported(&[buffer; 3], 0));
        assert!(unsupported(&[image; 2], 0));
        assert!(matches!(checked(&[buffer], 6), Err(Error::Wrong(_))));
    }
}
