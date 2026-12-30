//! Where a chart's states and transitions are drawn.

use hilspy_chart::{Chart, State};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

pub const MIN_W: f64 = 110.0;
pub const MIN_H: f64 = 50.0;

impl Rect {
    pub fn of(s: &State) -> Self {
        Self {
            x: s.x,
            y: s.y,
            w: s.w.max(MIN_W),
            h: s.h.max(MIN_H),
        }
    }

    pub fn center(&self) -> (f64, f64) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x <= self.x + self.w && y >= self.y && y <= self.y + self.h
    }

    /// Where the line from the center towards a point crosses the border.
    fn border(&self, (tx, ty): (f64, f64)) -> (f64, f64) {
        let (cx, cy) = self.center();
        let (dx, dy) = (tx - cx, ty - cy);
        if dx == 0.0 && dy == 0.0 {
            return (cx, self.y);
        }
        let k = (self.w / 2.0 / dx.abs()).min(self.h / 2.0 / dy.abs());
        (cx + dx * k, cy + dy * k)
    }
}

pub fn index(chart: &Chart, id: &str) -> Option<usize> {
    chart.states.iter().position(|s| s.id == id)
}

/// Whether state `i` is `of` or inside it.
pub fn within(chart: &Chart, i: usize, of: usize) -> bool {
    let mut at = Some(i);
    for _ in 0..=chart.states.len() {
        match at {
            Some(a) if a == of => return true,
            Some(a) => {
                at = chart.states[a]
                    .parent
                    .as_deref()
                    .and_then(|p| index(chart, p));
            }
            None => return false,
        }
    }
    false
}

pub fn depth(chart: &Chart, i: usize) -> usize {
    (0..chart.states.len())
        .filter(|&a| a != i && within(chart, i, a))
        .count()
}

/// The states from the outside in, so that the inner are drawn on top.
pub fn order(chart: &Chart) -> Vec<usize> {
    let mut all: Vec<usize> = (0..chart.states.len()).collect();
    all.sort_by_key(|&i| depth(chart, i));
    all
}

/// The innermost state at a point, but none inside `except`.
pub fn hit(chart: &Chart, x: f64, y: f64, except: Option<usize>) -> Option<usize> {
    order(chart).into_iter().rev().find(|&i| {
        Rect::of(&chart.states[i]).contains(x, y) && !except.is_some_and(|e| within(chart, i, e))
    })
}

/// What encloses the chart, with a margin.
pub fn bounds(chart: &Chart) -> Rect {
    let mut b = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for s in &chart.states {
        let r = Rect::of(s);
        b = (
            b.0.min(r.x),
            b.1.min(r.y),
            b.2.max(r.x + r.w),
            b.3.max(r.y + r.h),
        );
    }
    if chart.states.is_empty() {
        b = (0.0, 0.0, 600.0, 300.0);
    }
    Rect {
        x: b.0 - 30.0,
        y: b.1 - 30.0,
        w: b.2 - b.0 + 60.0,
        h: b.3 - b.1 + 60.0,
    }
}

/// Make every parent of `i` large enough for what is inside it.
pub fn grow_parents(chart: &mut Chart, i: usize) {
    let mut child = i;
    for _ in 0..chart.states.len() {
        let Some(p) = chart.states[child]
            .parent
            .as_deref()
            .and_then(|p| index(chart, p))
        else {
            return;
        };
        let c = Rect::of(&chart.states[child]);
        let s = &mut chart.states[p];
        let (right, bottom) = (s.x + s.w.max(MIN_W), s.y + s.h.max(MIN_H));
        s.x = s.x.min(c.x - 20.0);
        s.y = s.y.min(c.y - 40.0);
        s.w = right.max(c.x + c.w + 20.0) - s.x;
        s.h = bottom.max(c.y + c.h + 20.0) - s.y;
        child = p;
    }
}

/// The drawn line of a transition.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub path: String,
    pub start: (f64, f64),
    /// Its middle, where it is bent.
    pub middle: (f64, f64),
    /// Where its label is, and what of the label is there (`text-anchor`).
    /// Of two lines between the same states, each has it on its outer side.
    pub label: (f64, f64),
    pub anchor: &'static str,
    /// How wide its label may be before it covers what the line connects.
    pub room: f64,
}

/// The line between two states (`nested`: one contains the other), bent
/// sideways by `bend`.
pub fn line(a: Rect, b: Rect, nested: bool, bend: f64) -> Line {
    if a == b {
        // A loop at the top right corner.
        let (x, y) = (a.x + a.w - 40.0, a.y);
        let up = 45.0 + bend.abs();
        return Line {
            path: format!(
                "M{:.1} {y:.1} C{:.1} {:.1} {:.1} {:.1} {:.1} {:.1}",
                x,
                x,
                y - up,
                a.x + a.w + 40.0,
                y - up / 2.0,
                a.x + a.w,
                y + 18.0
            ),
            start: (x, y),
            middle: (x + 20.0, y - up * 0.62),
            label: (x + 20.0, y - up * 0.62 - 6.0),
            anchor: "middle",
            room: 240.0,
        };
    }
    let (from, to) = if nested {
        // From the inside of the outer border to the near side of the inner.
        let a_outer = a.w * a.h > b.w * b.h;
        let (outer, inner) = if a_outer { (a, b) } else { (b, a) };
        let (cx, _) = inner.center();
        let o = (cx + 30.0, outer.y + outer.h);
        let i = (cx + 30.0, inner.y + inner.h);
        if a_outer {
            (o, i)
        } else {
            (i, o)
        }
    } else {
        // Two lines between the same states run beside each other.
        let ((ax, ay), (bx, by)) = (a.center(), b.center());
        let d = (bx - ax).hypot(by - ay).max(1.0);
        let (nx, ny) = (-(by - ay) / d, (bx - ax) / d);
        let k = bend + 14.0;
        let aim = ((ax + bx) / 2.0 + nx * k, (ay + by) / 2.0 + ny * k);
        (a.border(aim), b.border(aim))
    };
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let d = dx.hypot(dy).max(1.0);
    let (nx, ny) = (-dy / d, dx / d);
    let mid = (
        (from.0 + to.0) / 2.0 + nx * bend,
        (from.1 + to.1) / 2.0 + ny * bend,
    );
    // The control point that takes the curve through `mid`.
    let control = (
        2.0 * mid.0 - (from.0 + to.0) / 2.0,
        2.0 * mid.1 - (from.1 + to.1) / 2.0,
    );
    let (label, anchor, room) = if dx.abs() > dy.abs() {
        let side = if dx > 0.0 { 14.0 } else { -6.0 };
        // Above or below a bent line is space; beside it are the states.
        let room = if bend.abs() < 30.0 { dx.abs() } else { 240.0 };
        ((mid.0, mid.1 + side), "middle", room.max(90.0))
    } else if dy > 0.0 {
        ((mid.0 - 7.0, mid.1 + 4.0), "end", 150.0)
    } else {
        ((mid.0 + 7.0, mid.1 + 4.0), "start", 150.0)
    };
    Line {
        path: format!(
            "M{:.1} {:.1} Q{:.1} {:.1} {:.1} {:.1}",
            from.0, from.1, control.0, control.1, to.0, to.1
        ),
        start: from,
        middle: mid,
        label,
        anchor,
        room,
    }
}

/// The bend that takes the line of a transition through a point.
pub fn bend_to(a: Rect, b: Rect, (x, y): (f64, f64)) -> f64 {
    if a == b {
        return (a.y - y - 28.0).clamp(0.0, 300.0);
    }
    let ((ax, ay), (bx, by)) = (a.center(), b.center());
    let (dx, dy) = (bx - ax, by - ay);
    let d = dx.hypot(dy).max(1.0);
    let k = ((x - (ax + bx) / 2.0) * -dy + (y - (ay + by) / 2.0) * dx) / d;
    // Straight is easy to hit.
    if k.abs() < 8.0 {
        0.0
    } else {
        k.round()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn chart() -> Chart {
        Chart::parse(
            &json!({"name": "C", "step": 1, "states": [
                {"id": "A", "x": 100, "y": 100, "w": 200, "h": 200},
                {"id": "B", "parent": "A", "x": 120, "y": 140, "w": 120, "h": 60},
                {"id": "C", "x": 400, "y": 100, "w": 120, "h": 60}
            ]})
            .to_string(),
        )
        .unwrap()
    }

    #[test]
    fn finds_the_innermost_state() {
        let c = chart();
        assert_eq!(hit(&c, 130.0, 150.0, None), Some(1));
        assert_eq!(hit(&c, 130.0, 150.0, Some(1)), Some(0));
        assert_eq!(hit(&c, 130.0, 150.0, Some(0)), None);
        assert_eq!(hit(&c, 0.0, 0.0, None), None);
    }

    #[test]
    fn parents_grow_around_their_children() {
        let mut c = chart();
        c.states[1].x = 300.0;
        c.states[1].y = 90.0;
        grow_parents(&mut c, 1);
        let (p, i) = (Rect::of(&c.states[0]), Rect::of(&c.states[1]));
        assert!(p.contains(i.x, i.y) && p.contains(i.x + i.w, i.y + i.h));
        assert_eq!(p.x, 100.0);
        assert_eq!(p.y + p.h, 300.0);
    }

    #[test]
    fn lines_end_at_the_borders() {
        let c = chart();
        let (a, b) = (Rect::of(&c.states[0]), Rect::of(&c.states[2]));
        let l = line(a, b, false, 0.0);
        assert!((l.start.0 - 300.0).abs() < 1e-6, "{l:?}");
        assert_eq!(bend_to(a, b, (330.0, 160.0)), 0.0);
        assert!(bend_to(a, b, (330.0, 260.0)).abs() > 50.0);
    }
}
