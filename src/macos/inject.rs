use super::{keys::*, scroll::ScrollRemainder};
use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField as Field, CGEventFlags, CGEventSource, CGEventSourceStateID,
    CGEventTapLocation, CGEventType as Type, CGMouseButton, CGScrollEventUnit,
};
use std::{collections::BTreeSet, time::Instant};
// Quartz applies suppression to the source that posts the event. Keep it
// local to each executor thread, since CGEventSource isn't Send.
pub(super) fn source() -> Option<CFRetained<CGEventSource>> {
    thread_local! {
        static SOURCE: Option<CFRetained<CGEventSource>> = {
            let source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState);
            CGEventSource::set_local_events_suppression_interval(source.as_deref(),0.);
            source
        };
    }
    SOURCE.with(Clone::clone)
}

fn post(event: &CGEvent, flags: u64) {
    CGEvent::set_flags(Some(event), CGEventFlags(flags));
    post_raw(event);
}

fn post_raw(event: &CGEvent) {
    CGEvent::set_integer_value_field(Some(event), Field::EventSourceUserData, super::INJECTED);
    CGEvent::post(CGEventTapLocation::HIDEventTap, Some(event));
}

pub(super) fn media_event(data: u32, subtype: i16) -> Option<objc2::rc::Retained<CGEvent>> {
    let event = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
        NSEventType::SystemDefined,
        CGPoint::new(0., 0.),
        NSEventModifierFlags(0xa00),
        0.,
        0,
        None,
        subtype,
        data as isize,
        -1,
    )?;
    event.CGEvent()
}

#[derive(Default)]
pub struct Keyboard {
    pub flags: u64,
    held: BTreeSet<u16>,
}

impl Keyboard {
    pub fn key(&mut self, code: u16, down: bool) {
        if !down && !self.held.remove(&code) {
            return;
        }
        let repeat = down && !self.held.insert(code);
        if let Some(data) = media_data(code, down, repeat) {
            autoreleasepool(|_| {
                if let Some(cg) = media_event(data, 8) {
                    CGEvent::set_source(Some(&cg), source().as_deref());
                    post_raw(&cg);
                }
            });
            return;
        }
        let Some(vk) = virtual_key(code) else {
            return;
        };
        for (generic, l, r, left, right) in MODIFIERS {
            if vk == left || vk == right {
                let side = if vk == left { l } else { r };
                if down {
                    self.flags |= generic | side;
                } else {
                    self.flags &= !side;
                    if self.flags & (l | r) == 0 {
                        self.flags &= !generic;
                    }
                }
            }
        }
        if vk == 57 && down && !repeat {
            self.flags ^= 1 << 16;
        }
        if let Some(event) = CGEvent::new_keyboard_event(source().as_deref(), vk, down) {
            CGEvent::set_integer_value_field(
                Some(&event),
                Field::KeyboardEventAutorepeat,
                repeat.into(),
            );
            post(&event, self.flags);
        }
    }
    pub fn reset(&mut self) {
        while let Some(&code) = self.held.first() {
            self.key(code, false);
        }
        self.flags = 0;
    }
}
struct Click {
    button: u32,
    pos: (i16, i16),
    when: Instant,
    count: i64,
}
impl Click {
    fn next(last: Option<&Self>, button: u32, pos: (i16, i16), interval: f64) -> Self {
        let count = last
            .filter(|c| {
                c.button == button
                    && c.when.elapsed().as_secs_f64() <= interval
                    && c.pos.0.abs_diff(pos.0) <= 1
                    && c.pos.1.abs_diff(pos.1) <= 1
            })
            .map_or(1, |c| c.count.saturating_add(1));
        Self {
            button,
            pos,
            when: Instant::now(),
            count,
        }
    }
}

#[derive(Default)]
pub struct Mouse {
    buttons: u8,
    last: Option<Click>,
    scroll: ScrollRemainder,
}

const MOUSE_EVENTS: [[Type; 3]; 3] = [
    [
        Type::LeftMouseUp,
        Type::LeftMouseDown,
        Type::LeftMouseDragged,
    ],
    [
        Type::RightMouseUp,
        Type::RightMouseDown,
        Type::RightMouseDragged,
    ],
    [
        Type::OtherMouseUp,
        Type::OtherMouseDown,
        Type::OtherMouseDragged,
    ],
];

impl Mouse {
    fn send(&self, kind: Type, index: u32, pos: (i16, i16), flags: u64) {
        let point = CGPoint::new(pos.0.into(), pos.1.into());
        if let Some(event) =
            CGEvent::new_mouse_event(source().as_deref(), kind, point, CGMouseButton(index))
        {
            let click = self
                .last
                .as_ref()
                .filter(|c| c.button == index)
                .map_or(0, |c| c.count);
            CGEvent::set_integer_value_field(Some(&event), Field::MouseEventClickState, click);
            if self.buttons != 0 || kind == Type::MouseMoved {
                let (x, y) = super::cursor();
                CGEvent::set_integer_value_field(
                    Some(&event),
                    Field::MouseEventDeltaX,
                    i64::from(pos.0) - i64::from(x),
                );
                CGEvent::set_integer_value_field(
                    Some(&event),
                    Field::MouseEventDeltaY,
                    i64::from(pos.1) - i64::from(y),
                );
            }
            post(&event, flags);
        }
    }
    pub fn motion(&self, pos: (i16, i16), flags: u64) {
        if self.buttons == 0 {
            self.send(Type::MouseMoved, 0, pos, flags);
        } else {
            let index = self.buttons.trailing_zeros();
            self.send(MOUSE_EVENTS[index.min(2) as usize][2], index, pos, flags);
        }
    }
    pub fn button(&mut self, button: u8, down: bool, flags: u64) {
        let index = u32::from(button);
        let pos = super::cursor();
        if down {
            self.buttons |= 1 << index;
            self.last = Some(Click::next(
                self.last.as_ref(),
                index,
                pos,
                NSEvent::doubleClickInterval(),
            ));
        } else {
            self.buttons &= !(1 << index);
        }
        self.send(
            MOUSE_EVENTS[index.min(2) as usize][usize::from(down)],
            index,
            pos,
            flags,
        );
    }
    pub fn wheel(&mut self, x: i16, y: i16, flags: u64) {
        let (x, y) = self.scroll.lines(x, y);
        if (x, y) != (0, 0)
            && let Some(event) = CGEvent::new_scroll_wheel_event2(
                source().as_deref(),
                CGScrollEventUnit::Line,
                2,
                y,
                x,
                0,
            )
        {
            post(&event, flags);
        }
    }
    pub fn reset(&mut self) {
        while self.buttons != 0 {
            self.button(self.buttons.trailing_zeros() as u8, false, 0);
        }
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_count_requires_same_button_position_and_interval() {
        let first = Click::next(None, 0, (10, 20), 1.);
        let next = |button, pos, interval| Click::next(Some(&first), button, pos, interval).count;
        assert_eq!(next(0, (11, 19), 10.), 2);
        assert_eq!(next(1, (10, 20), 10.), 1);
        assert_eq!(next(0, (12, 20), 10.), 1);
        assert_eq!(next(0, (10, 20), -1.), 1);
    }
}
