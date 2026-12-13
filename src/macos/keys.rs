// Indexed by the virtual key codes in HIToolbox/Events.h. Values are
// linux/input-event-codes.h key numbers, with zero for unmapped keys.
#[rustfmt::skip]
const EVDEV: [u16; 128] = [
    30, 31, 32, 33, 35, 34, 44, 45, 46, 47, 86, 48, 16, 17, 18, 19, // 00
    21, 20,  2,  3,  4,  5,  7,  6, 13, 10,  8, 12,  9, 11, 27, 24, // 10
    22, 26, 23, 25, 28, 38, 36, 40, 37, 39, 43, 51, 53, 49, 50, 52, // 20
    15, 57, 41, 14,  0,  1,126,125, 42, 58, 56, 29, 54,100, 97,  0, // 30
   187, 83,  0, 55,  0, 78,  0, 69,115,114,113, 98, 96,  0, 74,188, // 40
   189,117, 82, 79, 80, 81, 75, 76, 77, 71,190, 72, 73,124, 89, 95, // 50
    63, 64, 65, 61, 66, 67, 94, 87, 93,183,186,184,  0, 68,127, 88, // 60
     0,185,110,102,104,111, 62,107, 60,109, 59,105,106,108,103,  0, // 70
];

pub fn evdev(vk: u16) -> Option<u16> {
    EVDEV.get(vk as usize).copied().filter(|&code| code != 0)
}
pub fn virtual_key(code: u16) -> Option<u16> {
    EVDEV
        .iter()
        .position(|&c| c == code && c != 0)
        .map(|i| i as u16)
}

// Quartz generic flags, device-dependent left/right flags and virtual keys.
pub const MODIFIERS: [(u64, u64, u64, u16, u16); 4] = [
    (1 << 17, 0x02, 0x04, 56, 60),
    (1 << 18, 0x01, 0x2000, 59, 62),
    (1 << 19, 0x20, 0x40, 58, 61),
    (1 << 20, 0x08, 0x10, 55, 54),
];

const MEDIA: &[(u16, u16)] = &[
    (0, 115),
    (1, 114),
    (2, 225),
    (3, 224),
    (7, 113),
    (14, 161),
    (16, 164),
    (17, 163),
    (18, 165),
    (19, 163),
    (20, 165),
];
pub fn media_code(data: u32) -> Option<u16> {
    MEDIA
        .iter()
        .find(|&&(nx, _)| u32::from(nx) == data >> 16)
        .map(|&(_, code)| code)
}
pub fn media_data(code: u16, down: bool, repeat: bool) -> Option<u32> {
    let &(nx, _) = MEDIA.iter().find(|&&(_, c)| c == code)?;
    Some((u32::from(nx) << 16) | if down { 0xa00 } else { 0xb00 } | u32::from(repeat))
}

#[test]
fn physical_keys_round_trip_including_both_modifier_sides() {
    for vk in 0..128 {
        if let Some(code) = evdev(vk) {
            assert_eq!(virtual_key(code), Some(vk));
        }
    }
    for (vk, code) in [
        (0, 30),
        (36, 28),
        (54, 126),
        (55, 125),
        (61, 100),
        (122, 59),
        (126, 103),
    ] {
        assert_eq!(evdev(vk), Some(code));
    }
    assert_eq!(evdev(255), None);
    assert_eq!(virtual_key(0), None);
}
