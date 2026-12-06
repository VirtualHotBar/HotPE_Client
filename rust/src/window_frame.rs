use crate::AppWindow;
use slint::ComponentHandle;
use slint::private_unstable_api::re_exports::{BuiltInMouseCursor, MouseCursorInner};
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::window::ResizeDirection;

const RESIZE_BORDER: f64 = 5.0;
const RESIZE_CORNER: f64 = 16.0;

pub fn install_resize_frame(window: &AppWindow) {
    let component = window.as_weak();
    let mut position = None;
    let mut previous_direction = None;
    window.window().on_winit_window_event(move |window, event| {
        let pressed = match event {
            WindowEvent::CursorMoved {
                position: current, ..
            } => {
                position = Some(*current);
                false
            }
            WindowEvent::CursorLeft { .. } => {
                position = None;
                false
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => false,
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => true,
            _ => return EventResult::Propagate,
        };

        let (direction, resizing) = window
            .with_winit_window(|native| {
                let direction = position
                    .and_then(|position| {
                        resize_direction(native.inner_size(), position, native.scale_factor())
                    })
                    .filter(|_| {
                        !native.is_decorated()
                            && native.is_resizable()
                            && native.fullscreen().is_none()
                            && !native.is_maximized()
                    });
                let resizing = pressed
                    && direction
                        .is_some_and(|direction| native.drag_resize_window(direction).is_ok());
                (direction, resizing)
            })
            .unwrap_or_default();

        if direction != previous_direction {
            previous_direction = direction;
            if let Some(component) = component.upgrade() {
                component
                    .set_frame_resize_cursor(MouseCursorInner::BuiltIn(resize_cursor(direction)));
            }
        }

        if resizing {
            EventResult::PreventDefault
        } else {
            EventResult::Propagate
        }
    });
}

fn resize_direction(
    size: PhysicalSize<u32>,
    position: PhysicalPosition<f64>,
    scale: f64,
) -> Option<ResizeDirection> {
    use ResizeDirection::*;

    let size = size.to_logical::<f64>(scale);
    let position = position.to_logical::<f64>(scale);
    let (x, y) = (position.x, position.y);
    if !(0.0..size.width).contains(&x) || !(0.0..size.height).contains(&y) {
        return None;
    }

    let left = x < RESIZE_BORDER;
    let right = x >= size.width - RESIZE_BORDER;
    let top = y < RESIZE_BORDER;
    let bottom = y >= size.height - RESIZE_BORDER;
    if !(left || right || top || bottom) {
        return None;
    }

    // Electron extends the side handles into the upper corners and both horizontal ends.
    let north = y < RESIZE_CORNER;
    let west = x < RESIZE_CORNER;
    let east = x >= size.width - RESIZE_CORNER;
    Some(match (north, bottom, west, east) {
        (true, _, true, _) => NorthWest,
        (true, _, _, true) => NorthEast,
        (true, _, _, _) => North,
        (_, true, true, _) => SouthWest,
        (_, true, _, true) => SouthEast,
        (_, true, _, _) => South,
        (_, _, true, _) => West,
        _ => East,
    })
}

fn resize_cursor(direction: Option<ResizeDirection>) -> BuiltInMouseCursor {
    match direction {
        Some(ResizeDirection::North) => BuiltInMouseCursor::NResize,
        Some(ResizeDirection::South) => BuiltInMouseCursor::SResize,
        Some(ResizeDirection::West) => BuiltInMouseCursor::WResize,
        Some(ResizeDirection::East) => BuiltInMouseCursor::EResize,
        Some(ResizeDirection::NorthWest) => BuiltInMouseCursor::NwResize,
        Some(ResizeDirection::NorthEast) => BuiltInMouseCursor::NeResize,
        Some(ResizeDirection::SouthWest) => BuiltInMouseCursor::SwResize,
        Some(ResizeDirection::SouthEast) => BuiltInMouseCursor::SeResize,
        None => BuiltInMouseCursor::Default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ResizeDirection::*;

    #[test]
    fn resize_hits_legacy_borders_and_asymmetric_corner_arms_at_any_dpi() {
        let cases = [
            ((4.0, 320.0), Some(West)),
            ((5.0, 320.0), None),
            ((894.0, 320.0), None),
            ((895.0, 320.0), Some(East)),
            ((450.0, 4.0), Some(North)),
            ((450.0, 5.0), None),
            ((450.0, 634.0), None),
            ((450.0, 635.0), Some(South)),
            ((15.0, 1.0), Some(NorthWest)),
            ((16.0, 1.0), Some(North)),
            ((1.0, 15.0), Some(NorthWest)),
            ((1.0, 16.0), Some(West)),
            ((6.0, 6.0), None),
            ((884.0, 4.0), Some(NorthEast)),
            ((895.0, 15.0), Some(NorthEast)),
            ((15.0, 635.0), Some(SouthWest)),
            ((4.0, 634.0), Some(West)),
            ((884.0, 635.0), Some(SouthEast)),
            ((895.0, 634.0), Some(East)),
            ((-1.0, 639.0), None),
            ((900.0, 0.0), None),
            ((899.0, 640.0), None),
            ((400.0, 20.0), None),
        ];
        for scale in [1.0, 1.25, 2.0] {
            let size = PhysicalSize::new((900.0 * scale) as u32, (640.0 * scale) as u32);
            for ((x, y), expected) in cases {
                let position = PhysicalPosition::new(x * scale, y * scale);
                assert_eq!(
                    resize_direction(size, position, scale),
                    expected,
                    "{x}, {y} at {scale}x"
                );
            }
        }
    }
}
