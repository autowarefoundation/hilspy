//! Make a profile of a Seyond sensor with its own angle table embedded.
//!
//! Robin-E1X and Hummingbird-D1 points take their direction from the
//! sensor's factory angle table. Save the table the sensor serves and embed
//! it in a copy of the default profile:
//!
//! ```sh
//! curl -o table.bin 'http://SENSOR:8010/command/?get_anglehv_table'
//! cargo run -p hilspy-core --example seyond_profile -- robin_e1x table.bin unit.binpb [NAME]
//! ```
//!
//! `lidar:robin_e1x` with `profiles=unit.binpb` (or `lidar:NAME`) then reads
//! that sensor's packets, writes packets it reads, and serves the table over
//! HTTP (`http=HOST:8010`). NAME defaults to the model's profile name, which
//! the profiles file then overrides. Several sensors' profiles can go in one
//! file: pass an existing OUT and NAME to add one.

use hilspy_core::lidar::{self, proto, Model};
use prost::Message as _;

fn run(args: &[String]) -> Result<String, String> {
    let [model, table, out, rest @ ..] = args else {
        return Err("usage: seyond_profile MODEL TABLE OUT [NAME]".into());
    };
    let base = lidar::find(model, &[]).map_err(|e| e.to_string())?;
    let mut p = base.clone();
    if let Some(name) = rest.first() {
        p.name = name.clone();
        p.aliases.clear();
    }
    let data = std::fs::read(table).map_err(|e| format!("{table}: {e}"))?;
    match &mut p.format {
        Some(proto::profile::Format::Seyond(l)) => {
            l.angle_table
                .as_mut()
                .ok_or_else(|| format!("{} packets take no angle table", p.model))?
                .table = data;
        }
        _ => return Err(format!("{} is not a Seyond sensor", p.model)),
    }
    // Check it loads: the table is the sensor's, of this model.
    let m = Model::new(Box::leak(Box::new(p.clone()))).map_err(|e| e.to_string())?;
    let mut set = match std::fs::read(out) {
        Ok(b) => proto::ProfileSet::decode(b.as_slice()).map_err(|e| format!("{out}: {e}"))?,
        Err(_) => proto::ProfileSet::default(),
    };
    set.profiles.retain(|q| q.name != p.name);
    set.profiles.push(p);
    std::fs::write(out, set.encode_to_vec()).map_err(|e| format!("{out}: {e}"))?;
    Ok(format!(
        "wrote {out}: profile {:?} ({}) with its angle table",
        m.name(),
        m.profile.model
    ))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(msg) => println!("{msg}"),
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}
