//! Which graphics card. Spout hands a picture over only between programs on the same one, so it
//! is the card that any program with a lot to draw takes.

/// What Windows says about a card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Card {
    pub name: String,
    pub vendor: u32,
    pub device: u32,
    /// Its own memory, in bytes.
    pub memory: u64,
    /// Windows calls it a software card.
    pub software: bool,
}

/// The software card that Windows always has, "Microsoft Basic Render Driver".
const BASIC: (u32, u32) = (0x1414, 0x8c);

impl Card {
    fn is_software(&self) -> bool {
        self.software || (self.vendor, self.device) == BASIC
    }
}

/// The place of the card with the most memory of its own, the first one of equals. A display that
/// exists only in software has none, and is no card for this.
pub(crate) fn largest(cards: &[Card]) -> Option<usize> {
    let real = |(_, card): &(usize, &Card)| !card.is_software() && card.memory > 0;
    let cards = cards.iter().enumerate().filter(real).rev();
    cards.max_by_key(|(_, card)| card.memory).map(|(i, _)| i)
}

/// A text in a field of fixed size: up to the first zero.
pub(crate) fn text(field: &[u16]) -> String {
    let end = field.iter().position(|&c| c == 0);
    String::from_utf16_lossy(&field[..end.unwrap_or(field.len())])
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    fn card(vendor: u32, device: u32, memory: u64, software: bool) -> Card {
        Card {
            name: "a card".into(),
            vendor,
            device,
            memory,
            software,
        }
    }

    /// A notebook with two cards and a display that exists only in software.
    fn notebook() -> Vec<Card> {
        vec![
            card(0x8086, 0x9a49, GB / 8, false),
            card(0x1b36, 0x0100, 0, false),
            card(0x10de, 0x28e0, 8 * GB, false),
            card(BASIC.0, BASIC.1, 0, true),
        ]
    }

    #[test]
    fn the_card_with_the_most_memory_is_taken_wherever_it_stands() {
        let mut cards = notebook();
        assert_eq!(largest(&cards), Some(2));
        cards.reverse();
        assert_eq!(largest(&cards), Some(1));
        cards.push(cards[1].clone());
        assert_eq!(largest(&cards), Some(1), "the first of two equals");
    }

    #[test]
    fn a_software_card_is_never_taken() {
        for vendor_and_device in [BASIC, (0x10de, 1)] {
            let (vendor, device) = vendor_and_device;
            let software = vendor_and_device != BASIC;
            let cards = [
                card(vendor, device, 16 * GB, software),
                card(0x10de, 2, GB, false),
            ];
            assert_eq!(largest(&cards), Some(1));
            assert_eq!(largest(&cards[..1]), None);
        }
        // Another card of the same maker, and another maker's card with the same number.
        assert_eq!(largest(&[card(BASIC.0, 0x8e, GB, false)]), Some(0));
        assert_eq!(largest(&[card(0x10de, BASIC.1, GB, false)]), Some(0));
    }

    #[test]
    fn without_memory_of_its_own_it_is_no_card() {
        assert_eq!(largest(&notebook()[1..2]), None);
        assert_eq!(largest(&[]), None);
    }

    #[test]
    fn a_name_ends_at_the_first_zero() {
        let field: Vec<u16> = "RTX 4060\0old".encode_utf16().collect();
        assert_eq!(text(&field), "RTX 4060");
        assert_eq!(text(&field[..3]), "RTX");
    }
}
