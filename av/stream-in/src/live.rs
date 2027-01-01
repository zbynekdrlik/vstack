//! One source as a texture, for a thread that waits for nothing.

use crate::line::named;
use crate::{Form, Line, LineError, Size, Taken};
use gpu_card::{Card, wgpu};
use ndi_stream::grafton_ndi::Ndi;
use std::any::Any;
use std::io;
use std::num::NonZeroU64;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::{Builder, JoinHandle};
use std::time::Duration;

/// A source that cannot be opened is tried again after this.
const AGAIN: Duration = Duration::from_secs(1);

/// The numbers before the points, as `Picture` in `colours.wgsl` has them.
const HEAD: usize = 6;

#[derive(Debug, thiserror::Error)]
pub enum LiveError {
    #[error(transparent)]
    Line(#[from] LineError),
    #[error(
        "the NDI source {name:?} sends {width} x {height} points, and {card} takes no such picture"
    )]
    Large {
        name: String,
        width: u32,
        height: u32,
        card: String,
    },
    #[error("{card} refuses a picture of the NDI source {name:?}")]
    Refused { name: String, card: String },
    #[error("the thread for the NDI source {name:?} does not start: {source}")]
    Thread { name: String, source: io::Error },
    #[error("the thread for the NDI source {name:?} has fallen over: {why}")]
    Fallen { name: String, why: String },
    #[error("the NDI source {0:?} is not followed any more: its `Receiver` is gone")]
    Over(String),
}

/// What a look at the source found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    /// There is no such source now. Its last picture stays.
    Nothing,
    /// The same picture as before.
    Same,
    /// A new one; [`Live::newest`] gives it.
    New,
    /// It is not known yet: the source is being opened, its first picture is on its way, or it takes
    /// longer than usual. Ask again with the next drawing.
    Waiting,
}

#[derive(Default)]
struct Wishes {
    /// Somebody has looked since the thread began with the last picture.
    is_asked: bool,
    /// Nobody will look again, or nobody shall.
    is_over: bool,
    /// Why the thread is gone although it was not over.
    fallen: Option<String>,
    /// What the thread knows now. It is not said twice.
    found: Option<Result<Seen, LiveError>>,
    /// The newest one that no look has found yet.
    picture: Option<Arc<wgpu::Texture>>,
}

/// Between the one who draws and the thread.
#[derive(Default)]
struct Desk {
    wishes: Mutex<Wishes>,
    changed: Condvar,
}

impl Desk {
    fn wishes(&self) -> MutexGuard<'_, Wishes> {
        self.wishes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wishes for the next picture, and takes what there is.
    fn ask(&self, name: &str) -> Result<(Seen, Option<Arc<wgpu::Texture>>), LiveError> {
        let mut wishes = self.wishes();
        wishes.is_asked = true;
        self.changed.notify_one();
        // It came before everything else that is known. Only an error is still to be said then.
        if let Some(picture) = wishes.picture.take() {
            wishes.found.take_if(|found| found.is_ok());
            return Ok((Seen::New, Some(picture)));
        }
        let name = || name.to_string();
        match (wishes.found.take(), &wishes.fallen) {
            (Some(found), _) => found.map(|seen| (seen, None)),
            _ if wishes.is_over => Err(LiveError::Over(name())),
            (None, Some(why)) => Err(LiveError::Fallen {
                name: name(),
                why: why.clone(),
            }),
            (None, None) => Ok((Seen::Waiting, None)),
        }
    }

    fn end(&self) {
        self.wishes().is_over = true;
        self.changed.notify_one();
    }

    /// Waits for the next wish. `false` when there will be none.
    fn next(&self) -> bool {
        let idle = |wishes: &mut Wishes| !wishes.is_asked && !wishes.is_over;
        let wishes = self.changed.wait_while(self.wishes(), idle);
        let mut wishes = wishes.unwrap_or_else(PoisonError::into_inner);
        wishes.is_asked = false;
        !wishes.is_over
    }

    /// Waits, unless the end comes before that.
    fn pause(&self, time: Duration) {
        let goes_on = |wishes: &mut Wishes| !wishes.is_over;
        drop(
            self.changed
                .wait_timeout_while(self.wishes(), time, goes_on),
        );
    }

    fn leave(&self, found: Result<Seen, LiveError>, picture: Option<Arc<wgpu::Texture>>) {
        let mut wishes = self.wishes();
        wishes.found = Some(found);
        if picture.is_some() {
            wishes.picture = picture;
        }
    }
}

/// Follows sources for one card, each on a thread of its own.
///
/// It is among the last things that a program lets go of, because that waits until all of these threads
/// have ended, up to half a second. A program that ended before them would fall over now and then: a
/// graphics driver does not stand it when the program ends while a thread still lets go of something.
pub struct Receiver {
    ndi: Ndi,
    pipeline: wgpu::RenderPipeline,
    threads: Vec<(Weak<Desk>, JoinHandle<()>)>,
    /// The last one to go, after everything that came from it.
    card: Card,
}

impl Receiver {
    pub fn new(card: &Card, ndi: &Ndi) -> Receiver {
        let code = wgpu::include_wgsl!("colours.wgsl");
        let module = card.device.create_shader_module(code);
        let descriptor = wgpu::RenderPipelineDescriptor {
            label: Some("colours of NDI"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("whole"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("colours"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
            }),
            multiview_mask: None,
            cache: None,
        };
        Receiver {
            ndi: ndi.clone(),
            pipeline: card.device.create_render_pipeline(&descriptor),
            threads: Vec::new(),
            card: card.clone(),
        }
    }

    /// Begins to receive `name`, the whole one: `COMPUTER (source)`. The source need not be there yet.
    pub fn follow(&mut self, name: &str) -> Result<Live, LiveError> {
        named(name)?;
        let ended = |(_, thread): &mut (_, JoinHandle<()>)| thread.is_finished();
        join(self.threads.extract_if(.., ended));
        let desk = Arc::new(Desk::default());
        let work = {
            let (ndi, name) = (self.ndi.clone(), name.to_string());
            let mut maker = Maker {
                name: name.clone(),
                pipeline: self.pipeline.clone(),
                points: None,
                textures: Vec::new(),
                card: self.card.clone(),
            };
            let desk = desk.clone();
            move || {
                let work = || follow(&desk, &ndi, &name, &mut maker);
                if let Err(panic) = catch_unwind(AssertUnwindSafe(work)) {
                    desk.wishes().fallen = Some(said(&*panic));
                }
            }
        };
        let thread = Builder::new().name("ndi-in".into()).spawn(work);
        let thread = thread.map_err(|source| LiveError::Thread {
            name: name.into(),
            source,
        })?;
        self.threads.push((Arc::downgrade(&desk), thread));
        // So the source is known at the first look, most often.
        desk.ask(name)?;
        Ok(Live {
            name: name.into(),
            desk,
            picked: None,
            given: None,
            _card: self.card.clone(),
        })
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        for desk in self.threads.iter().filter_map(|(desk, _)| desk.upgrade()) {
            desk.end();
        }
        join(self.threads.drain(..));
    }
}

fn join(threads: impl Iterator<Item = (Weak<Desk>, JoinHandle<()>)>) {
    for (_, thread) in threads {
        // Whoever looks at the source of one that fell over hears why.
        let _ = thread.join();
    }
}

/// What a thread said when it fell over.
fn said(panic: &(dyn Any + Send)) -> String {
    let text = panic.downcast_ref::<String>().cloned();
    let text = text.or_else(|| panic.downcast_ref::<&str>().map(|text| text.to_string()));
    text.unwrap_or_else(|| "nobody knows why".into())
}

/// One source, through its ends, returns and changes of size. To drop it takes no time.
pub struct Live {
    name: String,
    desk: Arc<Desk>,
    /// What the last look found, until `newest` gives it.
    picked: Option<Arc<wgpu::Texture>>,
    given: Option<Arc<wgpu::Texture>>,
    /// The last one to go, after everything that came from it.
    _card: Card,
}

impl Live {
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Takes what the thread has found since the last look, and asks it for the next picture. This waits
    /// for nothing.
    ///
    /// An error is said again and again as long as it lasts, at nearly every look, so write it into a log
    /// only when it is another one. When it is over the source goes on by itself. That never happens after
    /// [`LiveError::Fallen`] and [`LiveError::Over`], nor after any error of a card that is lost: then it
    /// takes a new card and a new [`Receiver`].
    pub fn look(&mut self) -> Result<Seen, LiveError> {
        let (seen, picture) = self.desk.ask(&self.name)?;
        if picture.is_some() {
            self.picked = picture;
        }
        Ok(seen)
    }

    /// The newest picture, also when the source is gone: the format is `Rgba8Unorm`, the colours are
    /// multiplied by how much each point covers, and a clone is the same one. Nothing is written into it
    /// before the next `newest` that follows a `look`, so give the work that draws from it to the card
    /// before that.
    pub fn newest(&mut self) -> Option<wgpu::Texture> {
        if let Some(picked) = self.picked.take() {
            self.given = Some(picked);
        }
        self.given.as_deref().cloned()
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        // The thread ends the line, which can take half a second.
        self.desk.end();
    }
}

/// What the thread does.
fn follow(desk: &Desk, ndi: &Ndi, name: &str, maker: &mut Maker) {
    while desk.next() {
        match Line::open(ndi, name, Size::Whole) {
            Ok(line) => return receive(line, desk, maker),
            Err(why) => {
                desk.leave(Err(why.into()), None);
                desk.pause(AGAIN);
            }
        }
    }
}

fn receive(mut line: Line, desk: &Desk, maker: &mut Maker) {
    loop {
        // Before the picture: the source may come in between, and then it has one.
        let is_there = line.is_there();
        let made = match line.ask() {
            Ok(Some(taken)) if taken.is_new() => {
                maker.texture(&taken).map(|picture| (true, Some(picture)))
            }
            Ok(taken) => Ok((taken.is_some(), None)),
            Err(why) => Err(why.into()),
        };
        match made {
            Ok((has_picture, picture)) => {
                let seen = match (is_there, has_picture) {
                    (false, _) => Seen::Nothing,
                    (true, true) => Seen::Same,
                    (true, false) => Seen::Waiting,
                };
                desk.leave(Ok(seen), picture);
            }
            Err(why) => {
                // The same picture is tried again at the next look, with nothing that could be broken.
                line.forget();
                maker.forget();
                // The last picture of a source that has gone is asked for too.
                let found = if is_there {
                    Err(why)
                } else {
                    Ok(Seen::Nothing)
                };
                desk.leave(found, None);
            }
        }
        if !desk.next() {
            return;
        }
    }
}

/// Where the points of a picture lie in the buffer, in words of four bytes.
#[derive(Debug, PartialEq, Eq)]
struct Places {
    row: usize,
    /// The first row of what each point covers, and how long those are.
    alpha: usize,
    alpha_row: usize,
    all: usize,
}

impl Places {
    fn of(form: Form, [width, height]: [u32; 2]) -> Places {
        let [width, height] = [width, height].map(|side| side as usize);
        let row = match form {
            Form::Uyvy | Form::Uyva => width.div_ceil(2),
            Form::Bgra | Form::Bgrx | Form::Rgba | Form::Rgbx => width,
        };
        let alpha_row = match form {
            Form::Uyva => width.div_ceil(4),
            _ => 0,
        };
        let alpha = row * height;
        Places {
            row,
            alpha,
            alpha_row,
            all: HEAD + alpha + alpha_row * height,
        }
    }
}

/// Makes textures of pictures.
struct Maker {
    name: String,
    pipeline: wgpu::RenderPipeline,
    /// The picture as it came, as large as the largest until now.
    points: Option<(wgpu::Buffer, wgpu::BindGroup)>,
    /// Of one size. One that somebody else has too is not written.
    textures: Vec<Arc<wgpu::Texture>>,
    /// The last one to go, after everything that came from it.
    card: Card,
}

impl Maker {
    /// It is with the card when this returns, so whatever is given to the card later draws from it.
    fn texture(&mut self, taken: &Taken) -> Result<Arc<wgpu::Texture>, LiveError> {
        let size = taken.size();
        let places = Places::of(taken.form(), size);
        let bytes = places.all as u64 * 4;
        let limits = self.card.device.limits();
        let fits = size
            .iter()
            .all(|side| *side <= limits.max_texture_dimension_2d)
            && bytes <= limits.max_buffer_size
            && bytes <= limits.max_storage_buffer_binding_size;
        if !fits {
            return Err(LiveError::Large {
                name: self.name.clone(),
                width: size[0],
                height: size[1],
                card: self.card.name.clone(),
            });
        }
        let texture = self.free(size);
        self.make_room(bytes);
        let refused = || LiveError::Refused {
            name: self.name.clone(),
            card: self.card.name.clone(),
        };
        let (points, bound) = self.points.as_ref().expect("there is room now");
        // The memory is that of the card already, and nobody waits while it is filled.
        let room = NonZeroU64::new(bytes).expect("there is a head");
        let room = self.card.queue.write_buffer_with(points, 0, room);
        let mut room = room.ok_or_else(refused)?;
        let form = taken.form() as u32;
        let words = [places.row, places.alpha, places.alpha_row].map(|of| of as u32);
        let head = [size[0], size[1], form, words[0], words[1], words[2]];
        for (at, word) in head.into_iter().enumerate() {
            let bytes = at * 4..at * 4 + 4;
            room.slice(bytes).copy_from_slice(&word.to_ne_bytes());
        }
        let mut write = |first: usize, step: usize, at: usize, row: &[u8]| {
            let at = (HEAD + first + step * at) * 4;
            room.slice(at..at + row.len()).copy_from_slice(row);
        };
        for (at, row) in taken.rows().enumerate() {
            write(0, places.row, at, row);
        }
        for (at, row) in taken.alpha().enumerate() {
            write(places.alpha, places.alpha_row, at, row);
        }
        drop(room);

        let mut encoder = self.card.device.create_command_encoder(&Default::default());
        let view = texture.create_view(&Default::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, bound, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
        self.card.submit(encoder).ok_or_else(refused)?;
        Ok(texture)
    }

    /// A texture that nobody else has. There are four at most: one that is drawn, one that the last look
    /// has found, one that waits for the next look, and this.
    fn free(&mut self, size: [u32; 2]) -> Arc<wgpu::Texture> {
        self.textures
            .retain(|one| [one.width(), one.height()] == size);
        let mut textures = self.textures.iter_mut();
        if let Some(free) = textures.find_map(|one| Arc::get_mut(one).is_some().then_some(one)) {
            return free.clone();
        }
        let usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC;
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let made = Arc::new(self.card.target("a picture of NDI", format, size, usage));
        self.textures.push(made.clone());
        made
    }

    fn forget(&mut self) {
        self.points = None;
        self.textures.clear();
    }

    fn make_room(&mut self, bytes: u64) {
        if self
            .points
            .as_ref()
            .is_some_and(|(points, _)| points.size() >= bytes)
        {
            return;
        }
        let device = &self.card.device;
        let points = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("a picture as NDI sends it"),
            size: bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bound = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: points.as_entire_binding(),
            }],
        });
        self.points = Some((points, bound));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rows_lie_one_behind_the_other_in_whole_words() {
        let of = |row, alpha, alpha_row, all| Places {
            row,
            alpha,
            alpha_row,
            all,
        };
        for (form, size, wanted) in [
            (Form::Uyvy, [6, 5], of(3, 15, 0, 21)),
            (Form::Uyva, [6, 5], of(3, 15, 2, 31)),
            (Form::Uyva, [8, 2], of(4, 8, 2, 18)),
            (Form::Bgra, [6, 5], of(6, 30, 0, 36)),
            (Form::Rgbx, [3, 2], of(3, 6, 0, 12)),
        ] {
            assert_eq!(Places::of(form, size), wanted, "{form:?} {size:?}");
        }
    }
}
