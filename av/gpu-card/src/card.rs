//! The graphics card, which is opened and closed through one door.
//!
//! A program has more than one card open: the wall has one, and the page has its own for the
//! pictures it shows. What lies under wgpu does not bear it when one is opened while another one is
//! opened or closed. The Vulkan loader 1.4.341 walks its list of cards without a lock, and the
//! software card of Windows falls in its own compiler; both end the program with a memory fault.
//! So there is one door for the whole program, and one card at a time goes through it. Drawing
//! does not touch it.
//!
//! The software card of Windows falls in its compiler also while drawing: it compiles a shader when
//! it is first given work with it. So software cards get their work one after the other
//! ([`Card::submit`]). A card of its own hardware never waits there.
//!
//! wgpu closes a card when the last thing that came from it is gone. Whoever keeps such things
//! therefore keeps the [`Card`] too, as its last field, so that it is dropped after them.

use crate::ring::GpuError;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

fn door() -> MutexGuard<'static, ()> {
    static DOOR: Mutex<()> = Mutex::new(());
    DOOR.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Of all software cards.
fn compiler() -> MutexGuard<'static, ()> {
    static COMPILER: Mutex<()> = Mutex::new(());
    COMPILER.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a card gets its work only when no other such card does: one whose work the processor
/// does.
fn takes_turns(kind: wgpu::DeviceType) -> bool {
    kind == wgpu::DeviceType::Cpu
}

/// What the card has to be. With nothing said it is the fastest one.
#[derive(Clone, Copy, Default)]
pub struct Wanted<'a> {
    /// What it can do beyond what every card does. A card that cannot is left out.
    pub features: wgpu::Features,
    /// The interfaces it may be driven through, `None` for any. This goes before `WGPU_BACKEND`.
    pub backends: Option<wgpu::Backends>,
    /// Whether it may be this one. Another program's picture, for example, can be taken over only
    /// on the card where it lies, and [`wgpu::Adapter::as_hal`] says which one that is. It is asked
    /// at the door, so it must not open or close a card itself. A card that two interfaces drive
    /// comes twice; [`wgpu::Adapter::get_info`] tells them apart.
    pub fits: Option<&'a dyn Fn(&wgpu::Adapter) -> bool>,
}

/// A clone is the same card.
#[derive(Clone)]
pub struct Card(Arc<Closing>);

/// What a [`Card`] is made of.
pub struct Open {
    /// Its name and the interface it is driven through.
    pub name: String,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    takes_turns: bool,
}

/// Empty only while it is dropped.
struct Closing(Option<Open>);

impl Drop for Closing {
    fn drop(&mut self) {
        let _door = door();
        self.0 = None;
    }
}

impl Deref for Card {
    type Target = Open;

    fn deref(&self) -> &Open {
        self.0.0.as_ref().expect("it is there until the last drop")
    }
}

/// A build with debug assertions asks for the debugging of Vulkan, and wgpu then gives names to
/// things on the card. The loader 1.4.341 walks its list of cards for each name, and that is while
/// drawing, not at the door. Without it the tests have the same card as the wall.
fn asked() -> wgpu::InstanceDescriptor {
    let mut asked = wgpu::InstanceDescriptor::new_without_display_handle();
    // As in a release build.
    asked.flags = wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL;
    asked
}

/// Which cards are taken first: one of its own hardware, and the processor only when there is
/// nothing else.
fn rank(kind: wgpu::DeviceType) -> u8 {
    match kind {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu | wgpu::DeviceType::Other => 2,
        wgpu::DeviceType::Cpu => 3,
    }
}

fn name(info: &wgpu::AdapterInfo) -> String {
    format!("{} ({:?})", info.name, info.backend)
}

impl Card {
    /// The fastest card.
    pub fn open() -> Result<Card, GpuError> {
        Card::wanted(Wanted::default())
    }

    /// A card that can do more than every card does.
    pub fn with(features: wgpu::Features) -> Result<Card, GpuError> {
        Card::wanted(Wanted {
            features,
            ..Wanted::default()
        })
    }

    /// The fastest card of those that are wanted.
    pub fn wanted(wanted: Wanted) -> Result<Card, GpuError> {
        let _door = door();
        pollster::block_on(Open::new(wanted)).map(|open| Card(Arc::new(Closing(Some(open)))))
    }

    /// A texture to draw into.
    pub fn target(
        &self,
        label: &str,
        format: wgpu::TextureFormat,
        [width, height]: [u32; 2],
        usage: wgpu::TextureUsages,
    ) -> wgpu::Texture {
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
            format,
            usage: usage.union(wgpu::TextureUsages::RENDER_ATTACHMENT),
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
    }

    /// Gives work to the card; `None` when it refuses it. Nothing is given to it in another way.
    pub fn submit(&self, encoder: wgpu::CommandEncoder) -> Option<wgpu::SubmissionIndex> {
        let work = encoder.finish();
        let _compiler = self.takes_turns.then(compiler);
        #[expect(clippy::disallowed_methods, reason = "this is the one place")]
        self.queue.submit([work])
    }
}

/// The best ones first; of equal ones the order stays.
fn best_first<T>(mut cards: Vec<T>, kind: impl Fn(&T) -> wgpu::DeviceType) -> Vec<T> {
    cards.sort_by_key(|card| rank(kind(card)));
    cards
}

async fn choose(instance: &wgpu::Instance, wanted: &Wanted<'_>) -> Result<wgpu::Adapter, GpuError> {
    let can = |card: &wgpu::Adapter| card.features().contains(wanted.features);
    if wanted.fits.is_none() {
        let options = wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
            apply_limit_buckets: false,
        };
        let found = instance.request_adapter(&options).await;
        let found = found.map_err(|e| GpuError::NoCard(e.to_string()))?;
        if can(&found) {
            return Ok(found);
        }
    }
    let cards = instance.enumerate_adapters(wgpu::Backends::all()).await;
    let cards = best_first(cards, |card| card.get_info().device_type);
    let names: Vec<String> = cards.iter().map(|card| name(&card.get_info())).collect();
    let fits = |card: &wgpu::Adapter| can(card) && wanted.fits.is_none_or(|fits| fits(card));
    let found = cards.into_iter().find(fits);
    found.ok_or_else(|| {
        let has = wanted.features.iter_names();
        let has: String = has
            .map(|(feature, _)| format!("has {feature} and "))
            .collect();
        let names = names.join(", ");
        GpuError::NoCard(format!("of these none {has}fits: {names}"))
    })
}

/// What the program says goes before what the environment says.
fn through(
    mut asked: wgpu::InstanceDescriptor,
    said: Option<wgpu::Backends>,
) -> wgpu::InstanceDescriptor {
    asked.backends = said.unwrap_or(asked.backends);
    asked
}

impl Open {
    async fn new(wanted: Wanted<'_>) -> Result<Open, GpuError> {
        // For a diagnosis: WGPU_DEBUG, WGPU_VALIDATION, WGPU_BACKEND and the like.
        let asked = through(asked().with_env(), wanted.backends);
        let instance = wgpu::Instance::new(asked);
        let adapter = choose(&instance, &wanted).await?;
        let info = adapter.get_info();
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                required_features: wanted.features,
                ..Default::default()
            })
            .await
            .map_err(|e| GpuError::NoCard(format!("{}: {e}", info.name)))?;
        Ok(Open {
            name: name(&info),
            device,
            queue,
            takes_turns: takes_turns(info.device_type),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::thread::{Scope, ScopedJoinHandle, sleep};
    use std::time::{Duration, Instant};
    use wgpu::InstanceFlags;

    #[test]
    fn nothing_on_the_card_gets_a_name() {
        let flags = asked().flags;
        assert!(
            !flags.intersects(InstanceFlags::DEBUG | InstanceFlags::VALIDATION),
            "{flags:?}"
        );
    }

    /// Does it on a thread of its own and says how, once it is done or has waited for long enough.
    fn waits<'s, T: Send + 's>(
        scope: &'s Scope<'s, '_>,
        work: impl FnOnce() -> T + Send + 's,
    ) -> (bool, ScopedJoinHandle<'s, T>) {
        let end = Instant::now() + Duration::from_secs(2);
        let thread = scope.spawn(work);
        while !thread.is_finished() && Instant::now() < end {
            sleep(Duration::from_millis(5));
        }
        (!thread.is_finished(), thread)
    }

    /// The tests of the CI have only a software card.
    #[test]
    fn a_card_of_its_own_hardware_never_waits() {
        use wgpu::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu};
        assert_eq!(
            [Cpu, DiscreteGpu, IntegratedGpu].map(takes_turns),
            [true, false, false]
        );
    }

    #[test]
    fn a_software_card_gets_its_work_only_when_no_other_one_does() {
        let card = Card::open().unwrap();
        let waited = std::thread::scope(|scope| {
            let somebody = compiler();
            let (waited, done) = waits(scope, || {
                let nothing = card.device.create_command_encoder(&Default::default());
                card.submit(nothing).is_some()
            });
            drop(somebody);
            assert!(done.join().unwrap());
            waited
        });
        let kind = card.device.adapter_info().device_type;
        assert_eq!(waited, kind == wgpu::DeviceType::Cpu, "{kind:?}");
    }

    #[test]
    fn one_card_at_a_time_goes_through_the_door() {
        let card = Card::open().unwrap();
        let same = card.clone();
        let waited = std::thread::scope(|scope| {
            let somebody = door();
            let (opening, opened) = waits(scope, Card::open);
            let (still_in_use, _) = waits(scope, move || drop(card));
            let (closing, closed) = waits(scope, move || drop(same));
            // Before anything is judged: a card that is dropped here needs the door as well.
            drop(somebody);
            opened.join().unwrap().unwrap();
            closed.join().unwrap();
            [opening, still_in_use, closing]
        });
        assert_eq!(waited, [true, false, true], "opened, still in use, closed");
    }
    #[test]
    fn the_processor_draws_only_when_there_is_nothing_else() {
        use wgpu::DeviceType::{Cpu, DiscreteGpu, IntegratedGpu, Other, VirtualGpu};
        let kinds = vec![Cpu, Other, IntegratedGpu, VirtualGpu, DiscreteGpu];
        let kinds = best_first(kinds, |kind| *kind);
        assert_eq!(kinds, [DiscreteGpu, IntegratedGpu, Other, VirtualGpu, Cpu]);
    }

    #[test]
    fn of_all_cards_the_one_that_fits_is_opened() {
        let called = |card: &wgpu::Adapter| name(&card.get_info());
        let that = |fits: &dyn Fn(&wgpu::Adapter) -> bool| {
            let fits = Some(fits);
            Card::wanted(Wanted {
                fits,
                ..Wanted::default()
            })
        };
        let seen = RefCell::new(Vec::new());
        let nobody = that(&|card| {
            seen.borrow_mut().push(called(card));
            false
        });
        let error = nobody.err().expect("none fits").to_string();
        let seen = seen.into_inner();
        assert!(!seen.is_empty());
        for one in &seen {
            assert!(error.contains(one), "{error}");
            assert_eq!(that(&|card| called(card) == *one).unwrap().name, *one);
        }
    }

    #[test]
    fn a_card_is_driven_through_the_interface_that_is_said() {
        let through = |backends| {
            let backends = Some(backends);
            Card::wanted(Wanted {
                backends,
                ..Wanted::default()
            })
        };
        let all = [
            (wgpu::Backends::VULKAN, "(Vulkan)"),
            (wgpu::Backends::DX12, "(Dx12)"),
        ];
        let opened = all.map(|(backends, end)| {
            let card = through(backends).ok();
            card.inspect(|card| assert!(card.name.ends_with(end), "{} {end}", card.name))
        });
        assert!(opened.iter().any(Option::is_some));
        let none = through(wgpu::Backends::empty());
        assert!(matches!(none, Err(GpuError::NoCard(_))));
    }

    #[test]
    fn the_program_goes_before_the_environment() {
        let (vulkan, dx12) = (wgpu::Backends::VULKAN, wgpu::Backends::DX12);
        let environment = || wgpu::InstanceDescriptor {
            backends: dx12,
            ..asked()
        };
        assert_eq!(through(environment(), Some(vulkan)).backends, vulkan);
        assert_eq!(through(environment(), None).backends, dx12);
    }

    #[test]
    fn a_card_is_opened_with_what_is_asked_of_it() {
        let more = wgpu::Features::TEXTURE_COMPRESSION_BC;
        assert!(Card::with(more).unwrap().device.features().contains(more));
        assert!(!Card::open().unwrap().device.features().contains(more));
    }

    #[test]
    fn a_card_that_cannot_do_it_is_left_out() {
        // No card has all there is: some are for other interfaces.
        for fits in [
            None,
            Some(&(|_: &wgpu::Adapter| true) as &dyn Fn(&_) -> bool),
        ] {
            let features = wgpu::Features::all();
            let nobody = Card::wanted(Wanted {
                features,
                fits,
                ..Wanted::default()
            });
            let error = nobody.err().expect("no card has everything");
            let error = error.to_string();
            assert!(
                error.contains(" has TEXTURE_COMPRESSION_BC and "),
                "{error}"
            );
        }
    }
}
