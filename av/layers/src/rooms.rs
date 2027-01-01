//! Textures that are needed on the way, kept from one picture to the next.

/// So many pictures long a room that nobody takes is kept. One composer often draws two or three
/// pictures in turn, a fade and then the whole, and each of them needs its own rooms again.
const KEPT: u32 = 8;

struct Room<T> {
    size: [u32; 2],
    room: T,
    /// How many pictures ago it was taken: 0 is this one.
    ago: u32,
}

pub struct Rooms<T>(Vec<Room<T>>);

impl<T: Clone> Rooms<T> {
    pub fn new() -> Rooms<T> {
        Rooms(Vec::new())
    }

    /// Another picture begins: all rooms are free again.
    pub fn next(&mut self) {
        for room in &mut self.0 {
            room.ago += 1;
        }
        self.0.retain(|room| room.ago <= KEPT);
    }

    /// A room of this size that is not taken in this picture, a new one if there is none.
    pub fn take(&mut self, size: [u32; 2], make: impl FnOnce() -> T) -> T {
        let free = |room: &&mut Room<T>| room.ago > 0 && room.size == size;
        if let Some(room) = self.0.iter_mut().find(free) {
            room.ago = 0;
            return room.room.clone();
        }
        let room = make();
        self.0.push(Room {
            size,
            room: room.clone(),
            ago: 0,
        });
        room
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: [u32; 2] = [8, 4];
    const LARGE: [u32; 2] = [16, 4];

    /// Takes rooms of these sizes for a picture and says which ones they are.
    fn picture<const N: usize>(
        rooms: &mut Rooms<u32>,
        made: &mut u32,
        sizes: [[u32; 2]; N],
    ) -> [u32; N] {
        rooms.next();
        sizes.map(|size| {
            rooms.take(size, || {
                *made += 1;
                *made
            })
        })
    }

    #[test]
    fn a_room_is_used_again_by_the_next_picture_but_not_twice_in_one() {
        let (rooms, made) = (&mut Rooms::new(), &mut 0);
        assert_eq!(picture(rooms, made, [SMALL, SMALL, LARGE]), [1, 2, 3]);
        assert_eq!(picture(rooms, made, [LARGE, SMALL]), [3, 1]);
        assert_eq!(picture(rooms, made, [SMALL, SMALL, SMALL]), [1, 2, 4]);
    }

    #[test]
    fn a_room_that_nobody_takes_is_given_up_after_some_pictures() {
        let (rooms, made) = (&mut Rooms::new(), &mut 0);
        picture(rooms, made, [SMALL]);
        for _ in 1..KEPT {
            picture(rooms, made, []);
        }
        assert_eq!(picture(rooms, made, [SMALL]), [1]);
        for _ in 0..KEPT {
            picture(rooms, made, []);
        }
        assert_eq!(picture(rooms, made, [SMALL]), [2]);
        assert_eq!(rooms.0.len(), 1);
    }
}
