//! Lines and labels of a chart that keep clear of each other and of the
//! states, wherever the states are.
//!
//! A transition bent by hand (`bend`) keeps its line; each other line takes
//! the bend at which it meets the least. A label is only put where it touches
//! nothing, shortened as far as that needs, and left out where nothing fits:
//! no text is ever drawn over a line, a border or another text.

use hilspy_chart::Chart;

use crate::geometry::{index, line, within, Line, Rect};

/// Font sizes of style.css.
pub const LABEL: f64 = 11.0;
pub const CODE: f64 = 10.5;
const TITLE: f64 = 13.0;

const BENDS: [f64; 15] = [
    0.0, 25.0, -25.0, 50.0, -50.0, 80.0, -80.0, 120.0, -120.0, 170.0, -170.0, 230.0, -230.0, 300.0,
    -300.0,
];

/// How wide text in the monospaced font is: CJK characters are as wide as
/// they are high.
pub fn text_width(text: &str, size: f64) -> f64 {
    let wide = |c: char| matches!(c, '\u{1100}'..='\u{11ff}' | '\u{2e80}'..='\u{d7ff}' | '\u{f900}'..='\u{faff}' | '\u{fe30}'..='\u{fe6f}' | '\u{ff00}'..='\u{ff60}' | '\u{1f000}'..='\u{3ffff}');
    text.chars()
        .map(|c| if wide(c) { 1.0 } else { 0.61 })
        .sum::<f64>()
        * size
}

/// What shows of code in this width, on one line.
pub fn clip(text: &str, width: f64, size: f64) -> String {
    let mut one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text_width(&one, size) <= width {
        return one;
    }
    while !one.is_empty() && text_width(&one, size) + text_width("…", size) > width {
        one.pop();
    }
    one.push('…');
    one
}

#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    pub text: String,
    pub x: f64,
    /// Of its baseline.
    pub y: f64,
    /// SVG's `text-anchor`.
    pub anchor: &'static str,
    pub area: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub line: Line,
    pub label: Option<Label>,
}

/// The dot and arrow to the state entered first.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Initial {
    pub from: (f64, f64),
    pub to: (f64, f64),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Routes {
    /// Of each transition; none when a state of it is missing.
    pub transitions: Vec<Option<Route>>,
    pub initials: Vec<Initial>,
    /// How wide the code shown in each state may be.
    pub code: Vec<f64>,
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect { x, y, w, h }
}

fn overlap(a: &Rect, b: &Rect, margin: f64) -> bool {
    a.x < b.x + b.w + margin
        && b.x < a.x + a.w + margin
        && a.y < b.y + b.h + margin
        && b.y < a.y + a.h + margin
}

fn encloses(a: &Rect, b: &Rect) -> bool {
    b.x >= a.x && b.y >= a.y && b.x + b.w <= a.x + a.w && b.y + b.h <= a.y + a.h
}

type Point = (f64, f64);

fn segments_cross(a: Point, b: Point, c: Point, d: Point) -> bool {
    let side = |u: Point, v: Point, w: Point| (v.0 - u.0) * (w.1 - u.1) - (v.1 - u.1) * (w.0 - u.0);
    side(a, b, c) * side(a, b, d) < 0.0 && side(c, d, a) * side(c, d, b) < 0.0
}

/// A line as short straight pieces, and what encloses it.
struct Trace {
    points: Vec<Point>,
    area: Rect,
}

impl Trace {
    fn new(l: &Line) -> Self {
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for &(x, y) in &l.points {
            (x0, y0) = (x0.min(x), y0.min(y));
            (x1, y1) = (x1.max(x), y1.max(y));
        }
        Self {
            points: l.points.clone(),
            area: rect(x0, y0, x1 - x0, y1 - y0),
        }
    }

    fn touches(&self, r: &Rect, margin: f64) -> bool {
        if !overlap(&self.area, r, margin) {
            return false;
        }
        let (x0, y0) = (r.x - margin, r.y - margin);
        let (x1, y1) = (r.x + r.w + margin, r.y + r.h + margin);
        let inside = |p: Point| p.0 > x0 && p.0 < x1 && p.1 > y0 && p.1 < y1;
        self.points.windows(2).any(|s| {
            inside(s[0])
                || inside(s[1])
                || segments_cross(s[0], s[1], (x0, y0), (x1, y1))
                || segments_cross(s[0], s[1], (x1, y0), (x0, y1))
        })
    }

    fn crossings(&self, other: &Self) -> usize {
        if !overlap(&self.area, &other.area, 0.1) {
            return 0;
        }
        let pieces = |t: &Self| {
            t.points
                .windows(2)
                .map(|s| (s[0], s[1]))
                .collect::<Vec<_>>()
        };
        let theirs = pieces(other);
        pieces(self)
            .into_iter()
            .map(|(a, b)| {
                theirs
                    .iter()
                    .filter(|(c, d)| segments_cross(a, b, *c, *d))
                    .count()
            })
            .sum()
    }

    /// How much of it runs so close to another that they look like one.
    fn beside(&self, other: &Self) -> usize {
        if !overlap(&self.area, &other.area, 9.0) {
            return 0;
        }
        let near = |p: &Point| {
            let close = |q: &Point| (p.0 - q.0).hypot(p.1 - q.1) < 9.0;
            other.points.iter().any(close)
        };
        self.points.iter().filter(|p| near(p)).count()
    }
}

/// What lines and labels keep clear of.
struct Scene {
    states: Vec<Rect>,
    composite: Vec<bool>,
    /// Name and code at the top of states that contain others.
    heads: Vec<Rect>,
    initials: Vec<Rect>,
}

impl Scene {
    fn new(chart: &Chart) -> Self {
        let states: Vec<Rect> = chart.states.iter().map(Rect::of).collect();
        let composite: Vec<bool> = chart
            .states
            .iter()
            .map(|s| {
                chart
                    .states
                    .iter()
                    .any(|x| x.parent.as_deref() == Some(s.id.as_str()))
            })
            .collect();
        let mut heads = Vec::new();
        for ((s, r), _) in chart
            .states
            .iter()
            .zip(&states)
            .zip(&composite)
            .filter(|(_, c)| **c)
        {
            // With the dot of an active state before it, in bold.
            let w = text_width(&format!("● {}", s.id), TITLE) * 1.1;
            heads.push(rect(r.x + r.w / 2.0 - w / 2.0, r.y + 6.0, w, 17.0));
            let code = [
                ("entry", &s.entry),
                ("during", &s.during),
                ("exit", &s.exit),
            ]
            .into_iter()
            .find(|(_, c)| !c.trim().is_empty());
            if let Some((name, code)) = code {
                let text = clip(&format!("{name}: {code}"), r.w - 16.0, CODE);
                heads.push(rect(r.x + 9.0, r.y + 26.0, text_width(&text, CODE), 13.0));
            }
        }
        Self {
            states,
            composite,
            heads,
            initials: Vec::new(),
        }
    }

    /// How wide the code of a state may be: up to the first line over it.
    fn code_room(&self, i: usize, lines: &[Option<Trace>]) -> f64 {
        let r = self.states[i];
        let mut room = r.w - 16.0;
        let covered = |w: f64| {
            let code = rect(r.x + 9.0, r.y + 26.0, w, 13.0);
            lines.iter().flatten().any(|l| l.touches(&code, 1.0))
        };
        while self.composite[i] && room > 0.0 && covered(room) {
            room -= 10.0;
        }
        // Less than this says nothing.
        if room < 60.0 {
            0.0
        } else {
            room
        }
    }

    /// The dot goes above its state, or where that would cover something.
    fn place_initial(&mut self, state: usize) -> Initial {
        let r = self.states[state];
        let (right, bottom) = (r.x + r.w, r.y + r.h);
        let (l, m) = (r.x + 16.0, r.y + r.h / 2.0);
        let places = [
            ((l, r.y - 18.0), (l, r.y - 1.0)),
            ((right - 16.0, r.y - 18.0), (right - 16.0, r.y - 1.0)),
            ((r.x - 18.0, m), (r.x - 1.0, m)),
            ((l, bottom + 18.0), (l, bottom + 1.0)),
            ((right + 18.0, m), (right + 1.0, m)),
        ];
        let area = |(from, to): (Point, Point)| {
            let (x, y) = (from.0.min(to.0) - 5.0, from.1.min(to.1) - 5.0);
            let (w, h) = ((from.0 - to.0).abs(), (from.1 - to.1).abs());
            rect(x, y, w + 10.0, h + 9.0)
        };
        let free = |p: &(Point, Point)| {
            let a = area(*p);
            let covers = |i: usize| i != state && self.crosses_state(i, &a);
            !self.heads.iter().any(|h| overlap(h, &a, 0.0)) && !(0..self.states.len()).any(covers)
        };
        let place = places.into_iter().find(free).unwrap_or(places[0]);
        self.initials.push(area(place));
        Initial {
            from: place.0,
            to: place.1,
        }
    }

    /// Whether something would be on a state, or on the border of one that
    /// contains others.
    fn crosses_state(&self, i: usize, a: &Rect) -> bool {
        overlap(&self.states[i], a, 2.0)
            && !(self.composite[i] && {
                let s = self.states[i];
                encloses(&rect(s.x + 2.0, s.y + 2.0, s.w - 4.0, s.h - 4.0), a)
            })
    }

    /// How bad it is for a line to run where it does.
    fn cost(&self, chart: &Chart, i: usize, own: &Trace, lines: &[Option<Trace>]) -> f64 {
        let t = &chart.transitions[i];
        let ends = [index(chart, &t.from), index(chart, &t.to)];
        let mut cost = 0.0;
        for (k, r) in self.states.iter().enumerate() {
            let around = ends
                .iter()
                .flatten()
                .any(|&e| e != k && within(chart, e, k));
            if around {
                // Inside, as its ends are.
                let both = ends.iter().flatten().all(|&e| within(chart, e, k));
                if both && !encloses(r, &own.area) {
                    cost += 8.0;
                }
                continue;
            }
            // Its ends are on the border.
            let margin = if ends.contains(&Some(k)) { -3.0 } else { 4.0 };
            if own.touches(r, margin) {
                cost += 20.0;
            }
        }
        let on = |r: &&Rect| own.touches(r, 2.0);
        cost += 25.0 * self.heads.iter().filter(on).count() as f64;
        cost += 6.0 * self.initials.iter().filter(on).count() as f64;
        for (k, other) in lines.iter().enumerate() {
            let (Some(other), true) = (other, k != i) else {
                continue;
            };
            cost += 7.0 * own.crossings(other) as f64;
            cost += 0.8 * own.beside(other) as f64;
            // The numbers at the starts: not on each other or on a head.
            let ends = |t: &Trace| (t.points[0], t.points[t.points.len() - 1]);
            let ((a, a_end), (b, b_end)) = (ends(own), ends(other));
            for (p, q, room) in [(a, b, 17.0), (a, b_end, 13.0), (a_end, b, 13.0)] {
                if (p.0 - q.0).hypot(p.1 - q.1) < room {
                    cost += 5.0;
                }
            }
        }
        cost
    }

    fn free(&self, a: &Rect, lines: &[Option<Trace>], labels: &[Rect], numbers: &[Rect]) -> bool {
        let clear = |r: &Rect| !overlap(r, a, 2.0);
        labels.iter().all(clear)
            && numbers.iter().all(clear)
            && self.heads.iter().all(clear)
            && self.initials.iter().all(clear)
            && !(0..self.states.len()).any(|i| self.crosses_state(i, a))
            && !lines.iter().flatten().any(|l| l.touches(a, 1.5))
    }
}

/// The place of a label next to its line, with as much of the text as fits.
fn place_label(text: &str, own: &Trace, free: impl Fn(&Rect) -> bool) -> Option<Label> {
    let mut tried = String::new();
    for width in [300.0, 230.0, 180.0, 140.0, 110.0, 80.0, 55.0, 35.0] {
        let text = clip(text, width, LABEL);
        if text.is_empty() || text == tried {
            continue;
        }
        let w = text_width(&text, LABEL);
        for along in [0.5, 0.42, 0.58, 0.34, 0.66, 0.25, 0.75, 0.16, 0.84] {
            let last = (own.points.len() - 1) as f64;
            let (x, y) = own.points[(along * last).round() as usize];
            for (anchor, dx, dy) in [
                ("start", 7.0, 4.0),
                ("end", -7.0, 4.0),
                ("middle", 0.0, -7.0),
                ("middle", 0.0, 15.0),
                ("start", 5.0, -7.0),
                ("start", 5.0, 15.0),
                ("end", -5.0, -7.0),
                ("end", -5.0, 15.0),
                ("middle", 0.0, -18.0),
                ("middle", 0.0, 26.0),
            ] {
                let (x, y) = (x + dx, y + dy);
                let left = match anchor {
                    "start" => x,
                    "end" => x - w,
                    _ => x - w / 2.0,
                };
                let area = rect(left, y - 10.0, w, 13.0);
                if free(&area) {
                    return Some(Label {
                        text,
                        x,
                        y,
                        anchor,
                        area,
                    });
                }
            }
        }
        tried = text;
    }
    None
}

/// Guard and action of a transition, as its label.
pub fn label_text(chart: &Chart, i: usize) -> String {
    let t = &chart.transitions[i];
    match t.action.trim() {
        "" => t.guard.trim().to_owned(),
        action => format!("{} / {action}", t.guard.trim()),
    }
}

pub fn routes(chart: &Chart) -> Routes {
    let mut scene = Scene::new(chart);
    let initials = std::iter::once(&chart.initial)
        .chain(chart.states.iter().map(|s| &s.initial))
        .filter_map(|id| index(chart, id.as_deref()?))
        .collect::<Vec<_>>()
        .into_iter()
        .map(|i| scene.place_initial(i))
        .collect();

    let draw = |i: usize, bend: f64| {
        let t = &chart.transitions[i];
        let (a, b) = (index(chart, &t.from)?, index(chart, &t.to)?);
        let nested = a != b && (within(chart, a, b) || within(chart, b, a));
        Some(line(scene.states[a], scene.states[b], nested, bend))
    };
    let n = chart.transitions.len();
    let mut lines: Vec<Option<Line>> = (0..n).map(|i| draw(i, chart.transitions[i].bend)).collect();
    let mut traces: Vec<Option<Trace>> = lines.iter().map(|l| l.as_ref().map(Trace::new)).collect();
    // Each in turn, given the others, until none finds a better place.
    for _ in 0..4 {
        let mut changed = false;
        for i in 0..n {
            if chart.transitions[i].bend != 0.0 || lines[i].is_none() {
                continue;
            }
            let mut best: Option<(f64, Line, Trace)> = None;
            for bend in BENDS {
                // What a bend costs alone is too much for the later ones.
                let alone = bend.abs() / 60.0;
                if best.as_ref().is_some_and(|b| b.0 <= alone) {
                    continue;
                }
                let Some(l) = draw(i, bend) else { continue };
                let trace = Trace::new(&l);
                let cost = alone + scene.cost(chart, i, &trace, &traces);
                if best.as_ref().is_none_or(|b| cost < b.0) {
                    best = Some((cost, l, trace));
                }
            }
            if let Some((_, l, trace)) = best {
                changed |= lines[i].as_ref() != Some(&l);
                (lines[i], traces[i]) = (Some(l), Some(trace));
            }
        }
        if !changed {
            break;
        }
    }

    let numbers: Vec<Rect> = lines
        .iter()
        .flatten()
        .map(|l| rect(l.start.0 - 7.0, l.start.1 - 7.0, 14.0, 14.0))
        .collect();
    let mut labels: Vec<Rect> = Vec::new();
    let transitions = lines
        .into_iter()
        .enumerate()
        .map(|(i, line)| {
            let line = line?;
            let text = label_text(chart, i);
            let free = |a: &Rect| scene.free(a, &traces, &labels, &numbers);
            let label = place_label(&text, traces[i].as_ref()?, free);
            labels.extend(label.as_ref().map(|l| l.area));
            Some(Route { line, label })
        })
        .collect();
    let code = (0..chart.states.len())
        .map(|i| scene.code_room(i, &traces))
        .collect();
    Routes {
        transitions,
        initials,
        code,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Small states close to each other, and long guards.
    fn crowded() -> Chart {
        let on = |to: &str| format!("!stop_requested && mode_request == mode_{to}");
        let t =
            |from: &str, to: &str, guard: String| json!({"from": from, "to": to, "guard": guard});
        let mut transitions = vec![
            t("Off", "Auto", "mode_request == mode_Auto".into()),
            t("Off", "Eco", "mode_request == mode_Eco".into()),
            t("Off", "Sport", "mode_request == mode_Sport".into()),
            t(
                "Fault",
                "Off",
                "after(0.02) && mode_request == mode_Off".into(),
            ),
            t(
                "On",
                "Fault",
                "!remote && (overheated || pressure_lost)".into(),
            ),
            t("On", "Off", "!remote && mode_request == mode_Off".into()),
            t("On", "Off", "remote && standing && stop_requested".into()),
        ];
        for (a, b) in [("Auto", "Eco"), ("Auto", "Sport"), ("Eco", "Sport")] {
            transitions.push(t(a, b, on(b)));
            transitions.push(t(b, a, on(a)));
        }
        let entry = "remote = remote_requested; stop_requested = false; lamp = 0; horn = 0;";
        Chart::parse(
            &json!({"name": "C", "step": 1, "initial": "Off", "states": [
                {"id": "Off", "x": 30, "y": 50, "w": 180, "h": 80, "entry": "mode = mode_Off;"},
                {"id": "Fault", "x": 30, "y": 300, "w": 180, "h": 80},
                {"id": "On", "x": 390, "y": 50, "w": 480, "h": 340, "initial": "Auto", "entry": entry},
                {"id": "Auto", "parent": "On", "x": 530, "y": 100, "w": 180, "h": 60},
                {"id": "Eco", "parent": "On", "x": 420, "y": 290, "w": 180, "h": 60},
                {"id": "Sport", "parent": "On", "x": 660, "y": 290, "w": 180, "h": 60}
            ], "transitions": transitions})
            .to_string(),
        )
        .unwrap()
    }

    /// No label touches a line, a state, a border or another text.
    fn check_labels(chart: &Chart) -> Routes {
        let routes = routes(chart);
        let scene = Scene::new(chart);
        let all: Vec<&Route> = routes.transitions.iter().flatten().collect();
        for (i, r) in all.iter().enumerate() {
            let Some(l) = &r.label else { continue };
            for (k, other) in all.iter().enumerate() {
                assert!(!Trace::new(&other.line).touches(&l.area, 0.0), "{i} on {k}");
                let label = other.label.as_ref().filter(|_| k != i);
                assert!(label.is_none_or(|o| !overlap(&o.area, &l.area, 0.0)));
            }
            assert!((0..scene.states.len()).all(|s| !scene.crosses_state(s, &l.area)));
            assert!(scene.heads.iter().all(|h| !overlap(h, &l.area, 0.0)));
        }
        routes
    }

    fn crossings(routes: &Routes) -> usize {
        let t: Vec<Trace> = routes
            .transitions
            .iter()
            .flatten()
            .map(|r| Trace::new(&r.line))
            .collect();
        (0..t.len())
            .map(|i| (0..i).map(|k| t[i].crossings(&t[k])).sum::<usize>())
            .sum()
    }

    #[test]
    fn a_crowded_chart_stays_readable() {
        let c = crowded();
        let r = check_labels(&c);
        for (i, t) in r.transitions.iter().enumerate() {
            let l = t.as_ref().unwrap().label.as_ref();
            assert!(l.is_some(), "transition {i} has no label");
        }
        assert!(crossings(&r) <= 1);
        // Nor is a line on the name or the code of a state.
        let scene = Scene::new(&c);
        for (i, t) in r.transitions.iter().flatten().enumerate() {
            let trace = Trace::new(&t.line);
            assert!(!scene.heads.iter().any(|h| trace.touches(h, 0.0)), "{i}");
            let boxes = scene.states.iter().zip(&scene.composite);
            let crossed = boxes.filter(|(r, c)| !**c && trace.touches(r, -3.0));
            assert_eq!(crossed.count(), 0, "{i}");
        }
        // The dot of Auto is not on the code of On.
        let dot = r.initials[1].from;
        assert!(scene.heads.iter().all(|h| !h.contains(dot.0, dot.1)));
    }

    #[test]
    fn labels_touch_nothing_wherever_the_states_are() {
        let mut c = crowded();
        let mut seed = 1_u64;
        let mut random = |n: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            ((seed >> 33) % n) as f64
        };
        for _ in 0..60 {
            for s in &mut c.states {
                (s.x, s.y) = (random(900), random(600));
            }
            check_labels(&c);
        }
    }

    #[test]
    fn a_line_bent_by_hand_stays() {
        let mut c = crowded();
        c.transitions[0].bend = -140.0;
        let (a, b) = (Rect::of(&c.states[0]), Rect::of(&c.states[3]));
        let r = check_labels(&c);
        let first = r.transitions[0].as_ref().unwrap();
        assert_eq!(first.line, line(a, b, false, -140.0));
    }

    #[test]
    fn a_line_with_nothing_in_its_way_is_straight() {
        let mut c = crowded();
        c.transitions.truncate(1);
        c.states.retain(|s| s.id == "Off" || s.id == "Auto");
        c.states[1].parent = None;
        let (a, b) = (Rect::of(&c.states[0]), Rect::of(&c.states[1]));
        let r = routes(&c);
        assert_eq!(
            r.transitions[0].as_ref().unwrap().line,
            line(a, b, false, 0.0)
        );
    }

    #[test]
    fn wide_characters_take_more_room() {
        assert_eq!(clip("a  b", 100.0, 10.0), "a b");
        let (ascii, wide) = ("x".repeat(50), "速".repeat(50));
        for text in [ascii, wide] {
            let short = clip(&text, 100.0, 10.0);
            assert!(short.ends_with('…') && text_width(&short, 10.0) <= 100.0);
        }
    }
}
