//! Small drawings, each in one color, in a box 12 points across: what a
//! row says of the task or step it shows, quieter than an icon in full
//! color would be on every row.

use olo_interface::{Bounds, Hsla, Painter, PathBuilder, Pixels, point, px, size};

/// What a mark says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mark {
    /// Only a person can do it: a sign-off.
    Person,
    /// A person wants to watch it being done.
    Eye,
}

/// A mark's width.
pub const MARK: f32 = 12.0;

/// `mark` drawn in `ink`, in the 12 points square at `b`'s middle: set
/// on whole device pixels, its lines a whole number of them wide, so at
/// 1× each is a clear small drawing.
pub fn paint(g: &mut Painter, mark: Mark, b: Bounds<Pixels>, ink: Hsla) {
    let s = g.scale_factor();
    let snap = |v: Pixels| px((f32::from(v) * s).round() / s);
    let (x0, y0) = (snap(b.center().x - px(MARK / 2.0)), snap(b.center().y - px(MARK / 2.0)));
    // (A line's width: a point, in whole device pixels; its middle on a
    // pixel's middle where that's an odd number of them.)
    let w = s.round().max(1.0) / s;
    let half = w / 2.0;
    let at = |x: f32, y: f32| point(x0 + px(x + half), y0 + px(y + half));
    let mut path = PathBuilder::stroke(px(w));
    match mark {
        // A head over its shoulders, the line of them along the foot.
        Mark::Person => {
            let round = point(px(2.0), px(2.0));
            path.move_to(at(3.5, 3.0));
            path.arc_to(round, px(0.0), false, true, at(7.5, 3.0));
            path.arc_to(round, px(0.0), false, true, at(3.5, 3.0));
            path.move_to(at(1.0, 10.0));
            path.cubic_bezier_to(at(5.5, 7.0), at(1.0, 8.0), at(3.0, 7.0));
            path.cubic_bezier_to(at(10.0, 10.0), at(8.0, 7.0), at(10.0, 8.0));
            path.line_to(at(1.0, 10.0));
        }
        // An eye open: its two lids meeting at the corners, its pupil.
        Mark::Eye => {
            path.move_to(at(0.0, 5.5));
            path.cubic_bezier_to(at(11.0, 5.5), at(3.0, 1.0), at(8.0, 1.0));
            path.cubic_bezier_to(at(0.0, 5.5), at(8.0, 10.0), at(3.0, 10.0));
            let pupil = Bounds { origin: at(4.0, 4.0), size: size(px(3.0), px(3.0)) };
            g.paint_quad(olo_interface::fill(pupil, ink).corner_radii(px(1.5)));
        }
    }
    if let Ok(path) = path.build() {
        g.paint_path(path, ink);
    }
}
