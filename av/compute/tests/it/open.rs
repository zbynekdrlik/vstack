use std::ffi::CStr;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use card_compute::ash::{self, vk};
use card_compute::{Card, Choice, Error, Features, Kit, Wants};

use crate::common::{card, computing, open, run, LIMIT};

#[test]
fn a_card_is_what_the_application_was_shown() {
    let mut shown = None;
    let card = open(&Choice::Software, |found| {
        let compute = vk::QueueFlags::COMPUTE;
        assert_eq!(found.family(compute, compute), None);
        let wants = computing(found, &[1.0]);
        let family = wants.as_ref().map(|wants| wants.family);
        let most = found.limits.max_compute_work_group_count;
        shown = Some((found.name.to_owned(), found.physical, family, most));
        wants
    })
    .unwrap();
    let most = card.limits().max_compute_work_group_count;
    let is = (
        card.name().to_owned(),
        card.physical(),
        Some(card.family()),
        most,
    );
    assert_eq!(Some(is), shown);
    assert!(card.name().contains("llvmpipe"), "{}", card.name());
    assert_eq!(
        format!("{card:?}"),
        format!("Card({}, 1 lanes)", card.name())
    );
}

#[test]
fn a_card_nobody_wants_anything_of_is_not_opened() {
    let mut asked = 0;
    let nothing = open(&Choice::Software, |_| {
        asked += 1;
        None
    });
    let Err(Error::NoCard { choice, found }) = nothing else {
        panic!("{nothing:?}");
    };
    assert_eq!((choice, asked), (Choice::Software, 1));
    assert!(
        found.iter().any(|name| name.contains("llvmpipe")),
        "{found:?}"
    );
}

#[test]
fn a_card_that_is_not_there_is_not_shown() {
    let another = Choice::Named("a card nobody makes".into());
    let nothing = open(&another, |found| panic!("shown {}", found.name));
    assert!(matches!(nothing, Err(Error::NoCard { choice, .. }) if choice == another));
}

#[test]
fn extensions_are_turned_on() {
    let wanted = [
        ash::khr::push_descriptor::NAME,
        ash::ext::extended_dynamic_state::NAME,
    ];
    let opened = open(&Choice::Software, |found| {
        assert!(found.has(&[]) && found.has(&wanted));
        assert!(!found.has(&[wanted[0], c"VK_nobody_has_this"]));
        // Twice, as two parts of an application would ask for them.
        let extensions = wanted.into_iter().chain(wanted).collect();
        let wants = computing(found, &[1.0])?;
        Some(Wants {
            extensions,
            ..wants
        })
    });
    // A function of an extension is there only when that was turned on.
    let has = |card: &Card, function: &CStr| {
        let device = card.device().handle();
        // SAFETY: the device is of this instance, and the name ends with a 0.
        let there = unsafe { (card.instance()).get_device_proc_addr(device, function.as_ptr()) };
        there.is_some()
    };
    let (with, without) = (opened.unwrap(), card(1));
    for function in [c"vkCmdPushDescriptorSetKHR", c"vkCmdSetCullModeEXT"] {
        assert!(has(&with, function), "{function:?}");
        assert!(!has(&without, function), "{function:?}");
    }
}

#[test]
fn a_card_is_asked_for_every_wanted_feature() {
    let with = |want: fn(&mut Features)| {
        open(&Choice::Software, |found| {
            let mut wants = computing(found, &[1.0])?;
            want(&mut wants.features);
            Some(wants)
        })
    };
    // As `card_encode` needs it.
    let there = with(|features| features.vulkan11.sampler_ycbcr_conversion = vk::TRUE);
    assert!(there.is_ok(), "{there:?}");
    // What a processor has not, in each place where it can be asked for.
    let missing: [fn(&mut Features); 5] = [
        |features| features.core.sparse_residency8_samples = vk::TRUE,
        |features| features.vulkan11.protected_memory = vk::TRUE,
        |features| features.vulkan12.buffer_device_address_multi_device = vk::TRUE,
        |features| features.vulkan13.texture_compression_astc_hdr = vk::TRUE,
        |features| {
            // The driver says nothing about those that it has never heard of. This one it knows.
            let mesh = vk::PhysicalDeviceMeshShaderFeaturesEXT::default();
            let mesh = mesh.primitive_fragment_shading_rate_mesh_shader(true);
            features.more.push(Box::new(mesh));
        },
    ];
    for (n, want) in missing.into_iter().enumerate() {
        let refused = with(want);
        let missing = vk::Result::ERROR_FEATURE_NOT_PRESENT;
        assert!(
            matches!(refused, Err(Error::Vulkan(e)) if e == missing),
            "{n}: {refused:?}"
        );
    }
}

#[test]
fn queues_for_others_must_be_there() {
    let refused = open(&Choice::Software, |found| {
        let wants = computing(found, &[1.0])?;
        let all = found.families[wants.family as usize].queue_count;
        let others = vec![(wants.family, all)];
        Some(Wants { others, ..wants })
    });
    assert!(matches!(refused, Err(Error::Unsupported(_))), "{refused:?}");
}

#[test]
fn what_is_made_on_a_card_keeps_it_open() {
    let card = card(1);
    let kit = Kit::new(&card);
    assert!(Arc::ptr_eq(kit.card(), &card));
    assert_eq!(Arc::strong_count(&card), 2);
    drop(kit);
    assert_eq!(Arc::strong_count(&card), 1);
}

/// How many threads this process has: the software card computes on some of its own.
fn threads() -> usize {
    std::fs::read_dir("/proc/self/task").unwrap().count()
}

#[test]
fn a_closed_card_leaves_nothing_behind() {
    let before = threads();
    let card = card(2);
    let mut kit = Kit::new(&card);
    let commands = kit.command_buffers(1).unwrap()[0];
    // SAFETY: the job uses nothing, and the kit outlives it.
    unsafe { run(&card, commands, None, |_| ()) };
    assert!(threads() > before, "the card has no threads");
    drop((kit, card));
    // The system still lists a thread for a moment after somebody has seen its end.
    let started = Instant::now();
    while threads() > before && started.elapsed() < LIMIT {
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(threads(), before);
}
