use super::*;

fn model(name: &str) -> Model {
    Model::find(name, None).unwrap()
}

/// Polar points: every channel at `columns` azimuths, distances by channel.
fn grid(m: &Model, columns: &[f64]) -> (Points, Vec<(u16, f64, f64)>) {
    let (mut distance, mut azimuth, mut channel) = (Vec::new(), Vec::new(), Vec::new());
    let mut expect = Vec::new();
    for (k, base) in columns.iter().enumerate() {
        for (c, ch) in m.channels.iter().enumerate() {
            let d =
                (m.profile.min_range + 1.0 + c as f64 * 0.1 + k as f64).min(m.profile.max_range);
            let a = (base + ch.azimuth_offset).rem_euclid(360.0);
            distance.push(d);
            azimuth.push(a);
            channel.push(c as f64);
            expect.push((c as u16, a, d));
        }
    }
    (
        Points::Polar {
            distance,
            azimuth,
            channel,
        },
        expect,
    )
}

fn decode_all(m: &Model, packets: &[crate::Packet]) -> Cloud {
    let mut cloud = Cloud::default();
    for p in packets {
        if m.rotating() {
            assert_eq!(p.data.len(), m.packet_size());
        }
        let mut d = m.decode(&p.data, p.timestamp).unwrap();
        cloud.append(&mut d.cloud);
    }
    cloud
}

#[test]
fn every_profile_round_trips() {
    for name in names() {
        if !model(&name).rotating() {
            continue;
        }
        let m = model(&name);
        let mut enc = Encoder::new(&m, None, None).unwrap();
        let (_, _, step, _) = enc.columns(&m).unwrap();
        let start = m.profile.azimuth_start;
        // Column azimuths: on the encoder's grid, inside the azimuth range.
        let columns: Vec<f64> = [3usize, 10, 101]
            .iter()
            .map(|k| start + *k as f64 * step)
            .collect();
        let (points, expect) = grid(&m, &columns);
        let t0 = 1_760_000_000.25;
        let packets = enc.encode(&m, &points, None, t0).unwrap();
        let cloud = decode_all(&m, &packets);
        assert_eq!(cloud.len(), expect.len(), "{name}");
        let mut got: Vec<_> = (0..cloud.len())
            .map(|i| (cloud.channel[i], cloud.azimuth[i], cloud.distance[i]))
            .collect();
        got.sort_by(|a, b| (a.0, a.1).partial_cmp(&(b.0, b.1)).unwrap());
        let mut want = expect.clone();
        want.sort_by(|a, b| (a.0, a.1).partial_cmp(&(b.0, b.1)).unwrap());
        for (g, w) in got.iter().zip(&want) {
            assert_eq!(g.0, w.0, "{name}");
            let da = (f64::from(g.1) - w.1 + 180.0).rem_euclid(360.0) - 180.0;
            // Azimuths are quantized to the packet's resolution; a firing
            // sharing a block (VLP-16) is interpolated.
            assert!(da.abs() < 0.02, "{name}: azimuth {} vs {}", g.1, w.1);
            assert!(
                (f64::from(g.2) - w.2).abs() <= m.blocks().unwrap().distance_unit,
                "{name}"
            );
        }
        // Firing times follow the encoded scan start.
        let first = *cloud.time.iter().min().unwrap() as f64 * 1e-9;
        assert!(
            (first - (t0 + 3.0 * step / (6.0 * m.profile.rpm))).abs() < 2e-4,
            "{name}: {first}"
        );
        // Points lie on the unit sphere scaled by distance.
        for i in 0..cloud.len() {
            let r = (cloud.x[i].powi(2) + cloud.y[i].powi(2) + cloud.z[i].powi(2)).sqrt();
            assert!((r - cloud.distance[i]).abs() < 1e-3, "{name}");
        }
    }
}

#[test]
fn a_revolution_fills_whole_packets() {
    let m = model("pandar_xt32");
    let mut enc = Encoder::new(&m, None, None).unwrap();
    let packets = enc
        .encode(
            &m,
            &Points::Cartesian {
                x: vec![],
                y: vec![],
                z: vec![],
            },
            None,
            0.0,
        )
        .unwrap();
    // 0.18 degrees per firing at 600 rpm, 8 firings per packet.
    assert_eq!(packets.len(), 250);
    let seq: Vec<u32> = packets
        .iter()
        .map(|p| m.decode(&p.data, None).unwrap().sequence.unwrap())
        .collect();
    assert_eq!(seq, (0..250).collect::<Vec<_>>());
    let d = m.decode(&packets[1].data, None).unwrap();
    assert_eq!(d.rpm, Some(600));
    assert_eq!(d.return_mode.name, "strongest");
    assert!((d.groups[0].1 - 8.0 * 0.18).abs() < 1e-9);
}

#[test]
fn cartesian_points_go_to_the_nearest_elevation() {
    let m = model("vlp16");
    let mut enc = Encoder::new(&m, None, None).unwrap();
    // 10 m ahead at +1 degree (channel 1) and 20 m to the left at -15 (channel 0).
    let e1 = 1f64.to_radians();
    let e0 = (-15f64).to_radians();
    let points = Points::Cartesian {
        x: vec![10.0 * e1.cos(), 0.0],
        y: vec![0.0, 20.0 * e0.cos()],
        z: vec![10.0 * e1.sin(), 20.0 * e0.sin()],
    };
    let packets = enc.encode(&m, &points, Some(&[7.0, 300.0]), 0.0).unwrap();
    let c = decode_all(&m, &packets);
    assert_eq!(c.channel, vec![1, 0]);
    assert_eq!(c.intensity, vec![7, 255]);
    assert!((c.x[0] - 9.998).abs() < 0.01 && c.y[0].abs() < 0.01);
    assert!((c.azimuth[1] - 270.0).abs() < 0.02, "{}", c.azimuth[1]);
    assert!((c.y[1] - 19.319).abs() < 0.01, "{}", c.y[1]);
}

fn velodyne_packet(azimuths: [u16; 12], distance: u16, mode: u8, micros: u32) -> Vec<u8> {
    let mut p = vec![0u8; 1206];
    for (b, az) in azimuths.iter().enumerate() {
        let o = b * 100;
        p[o..o + 2].copy_from_slice(&[0xFF, 0xEE]);
        p[o + 2..o + 4].copy_from_slice(&az.to_le_bytes());
        for u in 0..32 {
            p[o + 4 + u * 3..o + 6 + u * 3].copy_from_slice(&distance.to_le_bytes());
            p[o + 6 + u * 3] = u as u8;
        }
    }
    p[1200..1204].copy_from_slice(&micros.to_le_bytes());
    p[1204] = mode;
    p[1205] = 0x22;
    p
}

#[test]
fn decodes_a_vlp16_packet() {
    let m = model("VLP-16");
    let az: [u16; 12] = std::array::from_fn(|b| 35_990 + 40 * b as u16);
    let p = velodyne_packet(az.map(|a| a % 36_000), 5000, 0x37, 1_500_000);
    // Received at 10:00:02 UTC on some day: the packet is 1.5 s past 10:00.
    let hour = 1_760_000_400.0 - 1_760_000_400f64 % 3600.0;
    let d = m.decode(&p, Some(hour + 2.0)).unwrap();
    assert_eq!(d.timestamp, ((hour + 1.5) * 1e9) as i64);
    assert_eq!(d.cloud.len(), 12 * 32);
    // Channel 0: -15 degrees, 10 m, azimuth 359.9.
    let a = 359.9f64.to_radians();
    let e = (-15f64).to_radians();
    assert_eq!(d.cloud.channel[0], 0);
    assert!((f64::from(d.cloud.x[0]) - 10.0 * e.cos() * a.cos()).abs() < 1e-4);
    assert!((f64::from(d.cloud.y[0]) + 10.0 * e.cos() * a.sin()).abs() < 1e-4);
    assert!((f64::from(d.cloud.z[0]) - 10.0 * e.sin()).abs() < 1e-4);
    // The second firing of a block is half way to the next block, across 0.
    assert_eq!(d.cloud.channel[16], 0);
    assert!(
        (d.cloud.azimuth[16] - 0.1).abs() < 1e-4,
        "{}",
        d.cloud.azimuth[16]
    );
    // Channel 1 fires 2.304 us after channel 0; firings are 55.296 us apart.
    assert_eq!(d.cloud.time[1] - d.cloud.time[0], 2304);
    assert_eq!(d.cloud.time[16] - d.cloud.time[0], 55_296);
    assert_eq!(d.cloud.intensity[5], 5);

    // Dual return: blocks pair up (last, strongest) at one azimuth.
    let az: [u16; 12] = std::array::from_fn(|b| 100 + 40 * (b / 2) as u16);
    let d = m
        .decode(&velodyne_packet(az, 5000, 0x39, 0), Some(hour))
        .unwrap();
    assert_eq!(d.return_mode.returns, ["last", "strongest"]);
    assert_eq!(d.groups.len(), 6);
    assert_eq!(&d.cloud.ret[..64].iter().filter(|r| **r == 1).count(), &32);
}

#[test]
fn decodes_a_hesai_header_and_date() {
    let m = model("xt32");
    let mut enc = Encoder::new(&m, Some(1200.0), Some("last")).unwrap();
    // 2025-10-09 08:00:00.123456 UTC
    let t = 1_759_996_800.123_456;
    let p = &enc
        .encode(
            &m,
            &Points::Cartesian {
                x: vec![],
                y: vec![],
                z: vec![],
            },
            None,
            t,
        )
        .unwrap()[0];
    let b = &p.data;
    assert_eq!(&b[..2], &[0xEE, 0xFF]);
    assert_eq!((b[6], b[7]), (32, 8));
    assert_eq!(b[1062], 0x38);
    assert_eq!(u16::from_le_bytes([b[1063], b[1064]]), 1200);
    assert_eq!(&b[1065..1071], &[125, 10, 9, 8, 0, 0]);
    let d = m.decode(b, None).unwrap();
    assert_eq!(d.rpm, Some(1200));
    // The last firing of the packet is 5.632 us after its timestamp.
    // The last of the packet's 8 firings is 5.632 us after the packet
    // timestamp: t + 7 x 50 us - 5.632 us, in whole microseconds.
    assert_eq!(d.timestamp, 1_759_996_800_123_800_000);
}

#[test]
fn rejects_other_packets() {
    let m = model("pandar_xt32");
    assert!(m.decode(&[0u8; 100], None).is_err());
    let mut enc = Encoder::new(&m, None, None).unwrap();
    let mut p = enc
        .encode(
            &m,
            &Points::Cartesian {
                x: vec![],
                y: vec![],
                z: vec![],
            },
            None,
            0.0,
        )
        .unwrap()
        .remove(0)
        .data;
    p[1062] = 0x99;
    assert!(m
        .decode(&p, None)
        .unwrap_err()
        .to_string()
        .contains("return mode 0x99"));
    p[1062] = 0x37;
    p[7] = 6;
    assert!(m
        .decode(&p, None)
        .unwrap_err()
        .to_string()
        .contains("not a pandar_xt32"));
    assert!(Encoder::new(&m, None, Some("last_strongest")).is_err());
    assert!(Encoder::new(&m, Some(0.0), None).is_err());
    assert!(Model::find("nope", None).is_err());
}

#[test]
fn names_and_aliases() {
    for (alias, name) in [
        ("VLP-16", "vlp16"),
        ("Pandar XT-32", "pandar_xt32"),
        ("OT128", "pandar_128e4x"),
        ("PandarAT128E2X", "pandar_at128"),
    ] {
        assert_eq!(model(alias).name(), name);
    }
}

#[test]
fn invalid_profiles_are_rejected() {
    let mut p = find("vlp16", &[]).unwrap().clone();
    p.channels.pop();
    let p: &'static Profile = Box::leak(Box::new(p));
    assert!(Model::new(p).unwrap_err().to_string().contains("channels"));
    let mut p = find("vlp16", &[]).unwrap().clone();
    let Some(proto::profile::Format::Layout(l)) = p.format.as_mut() else {
        panic!("{} has no block layout", p.name)
    };
    l.packet_size = 100;
    let p: &'static Profile = Box::leak(Box::new(p));
    assert!(Model::new(p).unwrap_err().to_string().contains("after the"));
}

/// Points on a grid over a scanning sensor's field of view, `d` metres away
/// (plus a little by column), in hilspy's frame.
fn fov_points(m: &Model, d: f64, step: f64) -> (Vec<f64>, Vec<f64>, Vec<f64>) {
    let p = m.profile;
    let (mut x, mut y, mut z) = (Vec::new(), Vec::new(), Vec::new());
    let mut az = p.azimuth_start + step / 2.0;
    let mut k = 0;
    while az < p.azimuth_end {
        let mut el = p.elevation_start + step / 2.0;
        while el < p.elevation_end {
            let r = d + (k % 7) as f64 * 0.37;
            let (a, e) = (az.to_radians(), el.to_radians());
            x.push(r * e.cos() * a.cos());
            y.push(-r * e.cos() * a.sin());
            z.push(r * e.sin());
            el += step;
        }
        az += step;
        k += 1;
    }
    (x, y, z)
}

/// Every decoded point lies within `tol` metres of an input point, and
/// `share` of the input points come back.
fn check_near(
    name: &str,
    input: &(Vec<f64>, Vec<f64>, Vec<f64>),
    cloud: &Cloud,
    tol: f64,
    share: f64,
) {
    let n = input.0.len();
    let mut hit = vec![false; n];
    for i in 0..cloud.len() {
        let (px, py, pz) = (
            f64::from(cloud.x[i]),
            f64::from(cloud.y[i]),
            f64::from(cloud.z[i]),
        );
        let (best, j) = (0..n)
            .map(|j| {
                let d = (input.0[j] - px).powi(2)
                    + (input.1[j] - py).powi(2)
                    + (input.2[j] - pz).powi(2);
                (d.sqrt(), j)
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .unwrap();
        assert!(
            best < tol,
            "{name}: point {i} ({px}, {py}, {pz}) is {best} m from the input"
        );
        hit[j] = true;
    }
    let back = hit.iter().filter(|h| **h).count() as f64 / n as f64;
    assert!(back >= share, "{name}: {back} of the input came back");
}

#[test]
fn scanning_profiles_round_trip() {
    for name in names() {
        let m = model(&name);
        if m.rotating() {
            continue;
        }
        let compact = matches!(&m.kind, Kind::Seyond(s) if s.channels == 8);
        // Sparse enough that each point has its own cell or slot.
        let step = if name == "hummingbird_d1" { 3.0 } else { 1.5 };
        let input = fov_points(&m, 20.0, step);
        let mut enc = Encoder::new(&m, None, None).unwrap();
        let t0 = 1_760_000_000.5;
        let packets = enc
            .encode(
                &m,
                &Points::Cartesian {
                    x: input.0.clone(),
                    y: input.1.clone(),
                    z: input.2.clone(),
                },
                Some(&[77.0]),
                t0,
            )
            .unwrap();
        assert!(
            packets.iter().all(|p| p.data.len() <= m.packet_size()),
            "{name}"
        );
        let cloud = decode_all(&m, &packets);
        // Seyond INNO/EN and Cepton keep each point's direction; COMPACT
        // blocks aim at the angle table's nearest slot.
        let tol = if compact {
            20.0 * (step / 2.0).to_radians()
        } else {
            0.02
        };
        check_near(&name, &input, &cloud, tol, if compact { 0.5 } else { 0.99 });
        assert!(cloud.intensity.iter().all(|i| *i == 77), "{name}");
        let (lo, hi) = (
            *cloud.time.iter().min().unwrap(),
            *cloud.time.iter().max().unwrap(),
        );
        let t0n = (t0 * 1e9) as i64;
        assert!(
            lo >= t0n - 1_000 && hi < t0n + 100_000_000,
            "{name}: times {lo}..{hi}"
        );
        // Frames: Seyond packets carry the frame index, Cepton the parity.
        let d = m.decode(&packets[0].data, None).unwrap();
        match d.frame {
            Frame::Index(0) => assert!(matches!(m.kind, Kind::Seyond(_)), "{name}"),
            Frame::Parity(ref runs) => assert_eq!(runs[0], (0, false), "{name}"),
            ref f => panic!("{name}: {f:?}"),
        }
        let again = enc
            .encode(
                &m,
                &Points::Cartesian {
                    x: input.0.clone(),
                    y: input.1.clone(),
                    z: input.2.clone(),
                },
                None,
                t0 + 0.1,
            )
            .unwrap();
        if let Frame::Index(i) = m.decode(&again[0].data, None).unwrap().frame {
            assert_eq!(i, 1, "{name}");
        }
        assert!(Encoder::new(&m, None, None)
            .unwrap()
            .encode(
                &m,
                &Points::Polar {
                    distance: vec![1.0],
                    azimuth: vec![0.0],
                    channel: vec![0.0]
                },
                None,
                t0
            )
            .is_err());
    }
}

#[test]
fn seyond_points_keep_their_exact_direction() {
    // INNO and EN blocks carry each channel's angles: after the SDK's
    // position correction, a point comes back within quantization.
    for name in ["falcon_k1", "falcon_k2", "robin_w"] {
        let m = model(name);
        let input = fov_points(&m, 3.0, 0.7);
        let mut enc = Encoder::new(&m, Some(600.0), None).unwrap();
        let packets = enc
            .encode(
                &m,
                &Points::Cartesian {
                    x: input.0.clone(),
                    y: input.1.clone(),
                    z: input.2.clone(),
                },
                None,
                10.0,
            )
            .unwrap();
        let cloud = decode_all(&m, &packets);
        check_near(name, &input, &cloud, 0.004, 0.99);
    }
}

#[test]
fn seyond_packets_are_checked() {
    let m = model("falcon_k2");
    let input = fov_points(&m, 10.0, 2.0);
    let mut enc = Encoder::new(&m, None, None).unwrap();
    let packets = enc
        .encode(
            &m,
            &Points::Cartesian {
                x: input.0,
                y: input.1,
                z: input.2,
            },
            None,
            1.0,
        )
        .unwrap();
    let mut data = packets[0].data.clone();
    assert!(m.decode(&data, None).is_ok());
    data[100] ^= 1;
    assert!(m
        .decode(&data, None)
        .unwrap_err()
        .to_string()
        .contains("checksum"));
    // A status packet (magic 0x186B) and an angle table hold no points.
    let mut status = vec![0u8; 64];
    status[0..2].copy_from_slice(&0x186Bu16.to_le_bytes());
    assert_eq!(m.decode(&status, None).unwrap().frame, Frame::None);
    let e1x = model("robin_e1x");
    let table = e1x.angle_table_packet().unwrap();
    assert_eq!(e1x.decode(&table, None).unwrap().frame, Frame::None);
    // A table round-trips and replaces the nominal one.
    let mut other = model("robin_e1x");
    other.set_angle_table(&table).unwrap();
    assert_eq!(other.angle_table_packet().unwrap(), table);
    assert!(other.set_angle_table(&table[..100]).is_err());
    assert!(model("falcon_k1").set_angle_table(&table).is_err());
    assert!(model("hummingbird_d1")
        .set_angle_table(&table)
        .unwrap_err()
        .to_string()
        .contains("item type"));
}

#[test]
fn cepton_frames_are_parity_runs() {
    let m = model("vista_x90");
    let input = fov_points(&m, 15.0, 1.0);
    let mut enc = Encoder::new(&m, None, None).unwrap();
    let pts = Points::Cartesian {
        x: input.0.clone(),
        y: input.1.clone(),
        z: input.2.clone(),
    };
    let packets = enc.encode(&m, &pts, None, 2.0).unwrap();
    let runs: Vec<bool> = packets
        .iter()
        .flat_map(|p| match m.decode(&p.data, None).unwrap().frame {
            Frame::Parity(r) => r.into_iter().map(|x| x.1).collect::<Vec<_>>(),
            f => panic!("{f:?}"),
        })
        .collect();
    assert!(!runs[0] && *runs.last().unwrap());
    assert_eq!(runs.windows(2).filter(|w| w[0] != w[1]).count(), 1);
    let d = m.decode(&packets[0].data, None).unwrap();
    assert_eq!(d.sequence, Some(0));
    assert!(m.decode(b"INFZ....", None).unwrap().frame == Frame::None);
    assert!(m.decode(b"\x01\x02\x03", None).is_err());
}

#[test]
fn cepton_sparse_frames_keep_their_timing_and_boundary() {
    let m = model("vista_x90");
    let mut enc = Encoder::new(&m, None, None).unwrap();
    let decode = |packets: &[crate::Packet]| {
        let mut runs = Vec::new();
        let mut time = Vec::new();
        for p in packets {
            let d = m.decode(&p.data, None).unwrap();
            let Frame::Parity(r) = d.frame else { panic!() };
            runs.extend(r.into_iter().map(|x| x.1));
            time.extend(d.cloud.time);
        }
        runs.dedup();
        (runs, time)
    };
    // 100 points over a 100 ms frame: 1 ms apart, more than a time delta holds.
    let input = fov_points(&m, 15.0, 1.0);
    let k = input.0.len() / 100;
    let pick = |v: &[f64]| v.iter().step_by(k).take(100).copied().collect::<Vec<_>>();
    let pts = Points::Cartesian {
        x: pick(&input.0),
        y: pick(&input.1),
        z: pick(&input.2),
    };
    let (runs, time) = decode(&enc.encode(&m, &pts, None, 2.0).unwrap());
    assert_eq!(time.len(), 100);
    let span = (time[99] - time[0]) as f64 * 1e-9;
    assert!((span - 0.099).abs() < 1e-5, "{span}");
    assert_eq!(runs, [false, true]);
    // A frame of one point, or none, still has both parities.
    for n in [0, 1] {
        let pts = Points::Cartesian {
            x: vec![10.0; n],
            y: vec![0.0; n],
            z: vec![0.0; n],
        };
        let (runs, time) = decode(&enc.encode(&m, &pts, None, 2.0).unwrap());
        assert_eq!(runs, [false, true]);
        assert_eq!(time.len(), n);
    }
}

#[test]
fn seyond_profiles_embed_a_sensor_table() {
    let nominal = model("robin_e1x");
    // A sensor's own table: the nominal one, every entry moved.
    let mut table = nominal.angle_table_packet().unwrap();
    let size = table.len();
    for o in (80..size - 512).step_by(4) {
        let v = i16::from_le_bytes([table[o], table[o + 1]]) + 7;
        table[o..o + 2].copy_from_slice(&v.to_le_bytes());
    }
    seyond::finish(&mut table, size);
    let with = |t: Vec<u8>| {
        let mut p = find("robin_e1x", &[]).unwrap().clone();
        let Some(Format::Seyond(l)) = &mut p.format else {
            unreachable!()
        };
        l.angle_table.as_mut().unwrap().table = t;
        Model::new(Box::leak(Box::new(p)))
    };
    let unit = with(table.clone()).unwrap();
    // The table is served as the sensor served it, and used to decode.
    assert_eq!(unit.angle_table_packet().unwrap(), table);
    assert_eq!(
        unit.command_info(10.0, 8010).unwrap().table.as_deref(),
        Some(table.as_slice())
    );
    let pts = fov_points(&unit, 20.0, 2.0);
    let pts = Points::Cartesian {
        x: pts.0,
        y: pts.1,
        z: pts.2,
    };
    let packets = Encoder::new(&unit, None, None)
        .unwrap()
        .encode(&unit, &pts, None, 1.0)
        .unwrap();
    let z = |m: &Model| m.decode(&packets[0].data, None).unwrap().cloud.z;
    assert_ne!(z(&unit), z(&nominal));
    // A table that is not the sensor's is refused.
    let mut bad = table.clone();
    bad[100] ^= 1;
    assert!(with(bad)
        .unwrap_err()
        .to_string()
        .contains("angle_table.table"));
    assert!(with(model("hummingbird_d1").angle_table_packet().unwrap()).is_err());
    // Falcon models answer get_model with the SDK's letter.
    assert_eq!(model("falcon_k2").command_info(10.0, 1).unwrap().model, "f");
    assert_eq!(
        model("robin_w").command_info(10.0, 1).unwrap().model,
        "Robin-W"
    );
    assert!(model("vlp16").command_info(10.0, 1).is_none());
}
