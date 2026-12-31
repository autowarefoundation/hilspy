//! What the FMU of a chart does in a run.

use hilspy_chart::{parse_event, region_name, Chart, NO_STATE};

use super::{Seen, MAP};
use crate::ecu::fmu::{Cover, Fmu};
use crate::error::{Error, Result};

/// Which variables of the FMU tell what the chart does.
pub(super) struct Watch {
    transitions: usize,
    /// The regions' variables; and of each state, its region (as a place in
    /// `regions`) and its value there, or its parent, which is parallel.
    regions: Vec<usize>,
    places: Vec<Place>,
    /// The chart's own variables.
    watched: Vec<usize>,
    /// By state: whether it was ever active.
    pub active: Vec<bool>,
    /// By transition: whether it was ever taken.
    pub taken: Vec<bool>,
}

#[derive(Clone, Copy)]
enum Place {
    Region(usize, i64),
    /// Active whenever its parent is; `None`: always.
    With(Option<usize>),
}

/// What the last look at a run showed.
pub(super) struct Last {
    regions: Vec<i64>,
    magnitudes: Vec<i32>,
    transition: usize,
}

pub(super) fn index(fmu: &Fmu, name: &str) -> Result<usize> {
    let i = fmu.variables.iter().position(|v| v.name == name);
    i.ok_or_else(|| Error::NotFound(format!("the FMU has no variable {name}")))
}

/// Note where the code has been since the last time.
pub(super) fn note_cover(cover: &mut Option<Cover>, seen: &mut Seen) {
    if let Some(cover) = cover {
        seen.0[MAP..].copy_from_slice(&cover.take());
    }
}

impl Watch {
    pub fn new(chart: &Chart, fmu: &Fmu) -> Result<Self> {
        let mut regions = Vec::new();
        let mut places = Vec::new();
        for s in &chart.states {
            let parent = s.parent.as_deref();
            let name = region_name(parent);
            let at = chart
                .states
                .iter()
                .position(|p| Some(p.id.as_str()) == parent);
            // A parallel state has no region: all inside are active.
            let Ok(variable) = index(fmu, &name) else {
                places.push(Place::With(at));
                continue;
            };
            let known = regions.iter().position(|r| *r == variable);
            let region = known.unwrap_or_else(|| {
                regions.push(variable);
                regions.len() - 1
            });
            let items = &fmu.variables[variable].items;
            let item = items.iter().find(|i| i.name == s.id && i.name != NO_STATE);
            places.push(Place::Region(region, item.map_or(0, |i| i.value)));
        }
        let own = |v: &&hilspy_chart::Variable| !v.causality.is_settable();
        let watched = chart.variables.iter().filter(own);
        let watched = watched
            .map(|v| index(fmu, &v.name))
            .collect::<Result<_>>()?;
        Ok(Self {
            transitions: chart.transitions.len(),
            regions,
            watched,
            active: vec![false; places.len()],
            taken: vec![false; chart.transitions.len()],
            places,
        })
    }

    fn is_active(&self, state: usize, regions: &[i64]) -> bool {
        match self.places[state] {
            Place::Region(r, value) => regions[r] == value,
            Place::With(parent) => parent.is_none_or(|p| self.is_active(p, regions)),
        }
    }

    /// At the start of a run.
    pub fn begin(&self) -> Last {
        Last {
            regions: vec![-1; self.regions.len()],
            magnitudes: vec![i32::MIN; self.watched.len()],
            transition: self.transitions,
        }
    }

    /// The transition a message of the FMU is about, noted.
    pub fn transition(&mut self, message: &str, last: &mut Last, seen: &mut Seen) -> Option<usize> {
        let k = parse_event(message)?.transition;
        seen.note(0, k);
        seen.note(1, last.transition * self.transitions + k);
        last.transition = k;
        *self.taken.get_mut(k)? = true;
        Some(k)
    }

    /// Note which states are active and how large the variables are, where
    /// that changed.
    pub fn look(&mut self, fmu: &Fmu, last: &mut Last, seen: &mut Seen) -> Result<()> {
        let mut now = Vec::with_capacity(self.regions.len());
        for r in &self.regions {
            now.push(fmu.get(*r)?.as_i64().unwrap_or(0));
        }
        if now != last.regions {
            last.regions = now;
            for s in 0..self.places.len() {
                if self.is_active(s, &last.regions) {
                    self.active[s] = true;
                    seen.note(2, s);
                }
            }
        }
        for (i, (v, last)) in self.watched.iter().zip(&mut last.magnitudes).enumerate() {
            let x = fmu.get(*v)?.as_f64().unwrap_or(0.0);
            // Small numbers one by one (counters, phases), others by size.
            let size = if x.fract() == 0.0 && x.abs() < 16.0 {
                x as i32
            } else {
                let size = x.abs().log2().clamp(-8.0, 38.0) as i32 + 9;
                16 * x.signum() as i32 + size * x.signum() as i32
            };
            if size != *last {
                *last = size;
                seen.note(3, i * 128 + (size + 64) as usize);
            }
        }
        Ok(())
    }
}
