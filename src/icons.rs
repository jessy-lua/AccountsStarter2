//! The icons of the buttons — drawn as vector shapes, there are no icon files.
//!
//! Every glyph is a drawing in a 24×24 box in the style of the Lucide icon set
//! (ISC licence): strokes of width 2 with round ends. An icon is painted in
//! the colour of the text it sits next to, like a font glyph — a button hands
//! that colour over — and, being vectors, it stays sharp at every size.

use egui::{Color32, CornerRadius, Painter, Pos2, Rect, Shape, Stroke, Vec2};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    /// A filled play triangle — `Start`.
    Play,
    /// A monitor with a down arrow — `Low video settings`.
    MonitorDown,
    /// An open folder — `Open user data`.
    FolderOpen,
    /// Two stacked sheets — `copy`.
    Copy,
    /// A check mark — `copied`.
    Check,
    /// A filled square — `stop`.
    Stop,
    /// A circular arrow — `restart`.
    Restart,
    /// Two circular arrows — `Reload`.
    Reload,
    /// A person — the account.
    User,
    /// A gamepad — the title of the window.
    Gamepad,
}

/// The edge of an icon in points.
pub const SIZE: f32 = 16.0;

/// Paints `icon` into `rect`, in `color`.
///
/// The glyph is drawn in its 24×24 box and that box is fitted into `rect`
/// (centred), so a non-square rect still gives an undistorted icon.
pub fn paint(painter: &Painter, icon: Icon, rect: Rect, color: Color32) {
    let scale = rect.width().min(rect.height()) / 24.0;
    let origin = rect.center() - Vec2::splat(12.0 * scale);
    // A point of the 24×24 box.
    let p = |x: f32, y: f32| Pos2::new(origin.x + x * scale, origin.y + y * scale);
    // The stroke of the glyph, `width` units wide (2 is the standard one).
    let stroke = |width: f32| Stroke::new(width * scale, color);
    // A point on a circle around (cx, cy); `degrees` is measured clockwise
    // from the right, the way it reads on screen (where y goes down).
    let on = |cx: f32, cy: f32, r: f32, degrees: f32| {
        let angle = degrees.to_radians();
        p(cx + r * angle.cos(), cy + r * angle.sin())
    };
    // Adds an arc to `points` (a short step keeps it round).
    let arc = |points: &mut Vec<Pos2>, cx: f32, cy: f32, r: f32, from: f32, to: f32| {
        let steps = ((to - from).abs() / 20.0).ceil().max(1.0);
        for i in 0..=steps as usize {
            points.push(on(cx, cy, r, from + (to - from) * i as f32 / steps));
        }
    };
    let radius = |units: f32| CornerRadius::same((units * scale).round().max(1.0) as u8);
    let middle = egui::StrokeKind::Middle;

    match icon {
        Icon::Play => {
            painter.add(Shape::convex_polygon(
                vec![p(7.5, 4.5), p(19.5, 12.0), p(7.5, 19.5)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Stop => {
            painter.add(Shape::rect_filled(
                Rect::from_two_pos(p(5.5, 5.5), p(18.5, 18.5)),
                radius(2.0),
                color,
            ));
        }
        Icon::Check => {
            painter.add(Shape::line(
                vec![p(4.0, 12.5), p(9.5, 18.0), p(20.0, 6.5)],
                stroke(2.4),
            ));
        }
        Icon::Copy => {
            // The sheet in front; the one behind is open where they overlap.
            painter.add(Shape::rect_stroke(
                Rect::from_two_pos(p(8.5, 8.5), p(20.5, 20.5)),
                radius(2.0),
                stroke(2.0),
                middle,
            ));
            let mut points = vec![p(15.5, 5.0)];
            arc(&mut points, 13.5, 5.0, 2.0, 0.0, -90.0);
            arc(&mut points, 5.0, 5.0, 2.0, 270.0, 180.0);
            arc(&mut points, 5.0, 13.5, 2.0, 180.0, 90.0);
            points.push(p(7.5, 15.5));
            painter.add(Shape::line(points, stroke(2.0)));
        }
        Icon::MonitorDown => {
            painter.add(Shape::rect_stroke(
                Rect::from_two_pos(p(2.5, 3.0), p(21.5, 17.0)),
                radius(2.0),
                stroke(2.0),
                middle,
            ));
            painter.add(Shape::line(vec![p(12.0, 17.0), p(12.0, 21.0)], stroke(2.0)));
            painter.add(Shape::line(vec![p(8.0, 21.0), p(16.0, 21.0)], stroke(2.0)));
            painter.add(Shape::line(vec![p(12.0, 6.5), p(12.0, 13.0)], stroke(2.0)));
            painter.add(Shape::line(
                vec![p(8.5, 9.5), p(12.0, 13.0), p(15.5, 9.5)],
                stroke(2.0),
            ));
        }
        Icon::FolderOpen => {
            // The inside of the folder (seen behind), then its back with the
            // tab and the flap in front — one line.
            let mut points = vec![p(6.0, 14.5), p(7.5, 11.5), p(9.5, 10.0), p(20.0, 10.0)];
            arc(&mut points, 20.0, 12.0, 2.0, -90.0, 0.0);
            points.push(p(20.0, 14.5));
            painter.add(Shape::line(points, stroke(2.0)));

            let mut points = vec![p(20.0, 8.0)];
            arc(&mut points, 18.0, 8.0, 2.0, 0.0, -90.0);
            points.push(p(12.0, 6.0));
            points.push(p(10.2, 4.0));
            arc(&mut points, 10.2, 2.0, 2.0, 90.0, 0.0);
            points.push(p(4.0, 2.0));
            arc(&mut points, 4.0, 4.0, 2.0, -90.0, -180.0);
            points.push(p(2.0, 18.0));
            arc(&mut points, 4.0, 18.0, 2.0, 180.0, 90.0);
            points.push(p(18.5, 20.0));
            points.push(p(20.0, 19.0));
            painter.add(Shape::line(points, stroke(2.0)));
        }
        Icon::Restart => {
            let mut points = Vec::new();
            arc(&mut points, 12.0, 12.0, 9.0, 90.0, 340.0);
            points.push(p(19.5, 5.5));
            points.push(p(21.0, 8.0));
            painter.add(Shape::line(points, stroke(2.0)));
            painter.add(Shape::line(
                vec![p(21.0, 3.0), p(21.0, 8.0), p(16.0, 8.0)],
                stroke(2.0),
            ));
        }
        Icon::Reload => {
            let mut points = Vec::new();
            arc(&mut points, 12.0, 12.0, 9.0, 180.0, 270.0);
            points.push(p(18.5, 5.5));
            points.push(p(21.0, 8.0));
            painter.add(Shape::line(points, stroke(2.0)));
            painter.add(Shape::line(
                vec![p(21.0, 3.0), p(21.0, 8.0), p(16.0, 8.0)],
                stroke(2.0),
            ));

            let mut points = Vec::new();
            arc(&mut points, 12.0, 12.0, 9.0, 0.0, 90.0);
            points.push(p(5.5, 18.5));
            points.push(p(3.0, 16.0));
            painter.add(Shape::line(points, stroke(2.0)));
            painter.add(Shape::line(
                vec![p(3.0, 21.0), p(3.0, 16.0), p(8.0, 16.0)],
                stroke(2.0),
            ));
        }
        Icon::User => {
            painter.add(Shape::circle_stroke(p(12.0, 7.5), 4.0 * scale, stroke(2.0)));
            let mut points = vec![p(19.5, 21.0)];
            arc(&mut points, 15.5, 17.0, 4.0, 0.0, 90.0);
            points.push(p(8.5, 21.0));
            arc(&mut points, 8.5, 17.0, 4.0, 90.0, 180.0);
            points.push(p(4.5, 21.0));
            painter.add(Shape::line(points, stroke(2.0)));
        }
        Icon::Gamepad => {
            painter.add(Shape::rect_stroke(
                Rect::from_two_pos(p(2.0, 7.0), p(22.0, 17.5)),
                radius(5.0),
                stroke(2.0),
                middle,
            ));
            painter.add(Shape::line(
                vec![p(6.5, 12.25), p(11.5, 12.25)],
                stroke(2.0),
            ));
            painter.add(Shape::line(vec![p(9.0, 9.75), p(9.0, 14.75)], stroke(2.0)));
            painter.add(Shape::circle_filled(p(15.5, 11.0), 1.1 * scale, color));
            painter.add(Shape::circle_filled(p(18.5, 13.5), 1.1 * scale, color));
        }
    }
}

/// The icon as an atom for a button: it is [`SIZE`] points wide and high and
/// takes the colour of the button's text (so it brightens under the pointer
/// together with the label).
pub fn atom(icon: Icon) -> egui::Atom<'static> {
    egui::Atom::paint(Vec2::splat(SIZE), move |ui, args| {
        paint(ui.painter(), icon, args.rect, args.fallback_text_color);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every glyph must paint without panicking — into a square, and into a
    /// narrow rect where the box is fitted by its height — and must work as
    /// the atom of a button.
    #[test]
    fn every_icon_paints() {
        let ctx = egui::Context::default();
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for icon in [
                Icon::Play,
                Icon::MonitorDown,
                Icon::FolderOpen,
                Icon::Copy,
                Icon::Check,
                Icon::Stop,
                Icon::Restart,
                Icon::Reload,
                Icon::User,
                Icon::Gamepad,
            ] {
                paint(
                    ui.painter(),
                    icon,
                    Rect::from_min_size(Pos2::ZERO, Vec2::splat(16.0)),
                    Color32::WHITE,
                );
                paint(
                    ui.painter(),
                    icon,
                    Rect::from_min_size(Pos2::ZERO, Vec2::new(60.0, 14.0)),
                    Color32::WHITE,
                );
                ui.add(egui::Button::new((atom(icon), "x")));
            }
        });
        output.drop_without_applying_deltas();
    }
}
