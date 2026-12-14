//! Turns Proxmox RRD rows into chart data, and the maths a chart needs:
//! downsampling that keeps peaks, monotone curves, nice ticks and labels.

use proxmox_api::{GuestRrdRow, NodeRrdRow, StorageRrdRow, Timeframe};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub t: i64,
    /// `None` is a gap: the line breaks there.
    pub v: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Series {
    pub name: &'static str,
    pub points: Vec<Point>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Bytes,
    BytesPerSec,
    Percent,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChartData {
    pub series: Vec<Series>,
    pub limit: Option<f64>,
    /// Stacked above `series[0]`.
    pub band: Option<Series>,
    pub unit: Unit,
}

fn series<R>(
    name: &'static str,
    rows: &[R],
    t: fn(&R) -> i64,
    f: impl Fn(&R) -> Option<f64>,
) -> Series {
    Series {
        name,
        points: rows
            .iter()
            .map(|r| Point {
                t: t(r),
                v: f(r).filter(|v| v.is_finite()),
            })
            .collect(),
    }
}

fn latest<R>(rows: &[R], f: impl Fn(&R) -> Option<f64>) -> Option<f64> {
    rows.iter()
        .rev()
        .find_map(|r| f(r).filter(|v| v.is_finite()))
}

fn data(series: Vec<Series>, limit: Option<f64>, unit: Unit) -> ChartData {
    ChartData {
        series,
        limit,
        band: None,
        unit,
    }
}

fn pct(v: Option<f64>) -> Option<f64> {
    v.map(|v| v * 100.0)
}

pub fn node_cpu(rows: &[NodeRrdRow]) -> ChartData {
    let s = series("CPU", rows, |r| r.time, |r| pct(r.cpu));
    data(vec![s], None, Unit::Percent)
}

/// Node memory used, per the binding mapping: `memtotal - memavailable`, else
/// `memused - arcsize`, else `memused`.
fn node_used(r: &NodeRrdRow) -> Option<f64> {
    match (r.memtotal, r.memavailable) {
        (Some(total), Some(avail)) => Some((total - avail).max(0.0)),
        _ => match (r.memused, r.arcsize) {
            (Some(used), Some(arc)) => Some((used - arc).max(0.0)),
            (used, _) => used,
        },
    }
}

pub fn node_memory(rows: &[NodeRrdRow]) -> ChartData {
    let used = series("Used", rows, |r| r.time, node_used);
    let has_cache = rows.iter().any(|r| r.arcsize.is_some_and(|a| a > 0.0));
    let band = has_cache.then(|| {
        series(
            "ZFS cache",
            rows,
            |r| r.time,
            |r| {
                let arc = r.arcsize?;
                let used = node_used(r)?;
                Some(
                    match r.memtotal {
                        Some(total) => arc.min((total - used).max(0.0)),
                        None => arc,
                    }
                    .max(0.0),
                )
            },
        )
    });
    ChartData {
        band,
        ..data(vec![used], latest(rows, |r| r.memtotal), Unit::Bytes)
    }
}

pub fn node_network(rows: &[NodeRrdRow]) -> ChartData {
    data(
        vec![
            series("In", rows, |r| r.time, |r| r.netin),
            series("Out", rows, |r| r.time, |r| r.netout),
        ],
        None,
        Unit::BytesPerSec,
    )
}

pub fn storage(rows: &[StorageRrdRow]) -> ChartData {
    data(
        vec![series("Used", rows, |r| r.time, |r| r.used)],
        latest(rows, |r| r.total),
        Unit::Bytes,
    )
}

pub fn guest_cpu(rows: &[GuestRrdRow]) -> ChartData {
    data(
        vec![series("CPU", rows, |r| r.time, |r| pct(r.cpu))],
        None,
        Unit::Percent,
    )
}

/// Host-side figure: `memhost` when present, else `mem`, against `maxmem`.
pub fn guest_memory(rows: &[GuestRrdRow]) -> ChartData {
    data(
        vec![series("Memory", rows, |r| r.time, |r| r.memhost.or(r.mem))],
        latest(rows, |r| r.maxmem),
        Unit::Bytes,
    )
}

pub fn guest_network(rows: &[GuestRrdRow]) -> ChartData {
    data(
        vec![
            series("In", rows, |r| r.time, |r| r.netin),
            series("Out", rows, |r| r.time, |r| r.netout),
        ],
        None,
        Unit::BytesPerSec,
    )
}

pub fn guest_disk_io(rows: &[GuestRrdRow]) -> ChartData {
    data(
        vec![
            series("Read", rows, |r| r.time, |r| r.diskread),
            series("Write", rows, |r| r.time, |r| r.diskwrite),
        ],
        None,
        Unit::BytesPerSec,
    )
}

/// Splits at gaps: each run of present values is one polyline.
pub fn segments(points: &[Point]) -> Vec<Vec<(i64, f64)>> {
    let mut out: Vec<Vec<(i64, f64)>> = Vec::new();
    let mut cur: Vec<(i64, f64)> = Vec::new();
    for p in points {
        match p.v {
            Some(v) => cur.push((p.t, v)),
            None => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Reduces to roughly `max_points` by keeping the min and the max of each
/// bucket in time order, so peaks survive. Gaps are kept as a single `None`
/// point and split a bucket into runs, each reduced on its own.
pub fn downsample(points: &[Point], max_points: usize) -> Vec<Point> {
    if points.len() <= max_points || max_points < 2 {
        return points.to_vec();
    }
    let buckets = max_points / 2;
    let size = points.len().div_ceil(buckets);
    let mut out = Vec::with_capacity(max_points);
    for bucket in points.chunks(size) {
        let mut i = 0;
        while i < bucket.len() {
            if bucket[i].v.is_none() {
                out.push(bucket[i]);
                while i < bucket.len() && bucket[i].v.is_none() {
                    i += 1;
                }
                continue;
            }
            let start = i;
            while i < bucket.len() && bucket[i].v.is_some() {
                i += 1;
            }
            let run = &bucket[start..i];
            let val = |p: &Point| p.v.unwrap_or(0.0);
            let mut min = 0;
            let mut max = 0;
            for (k, p) in run.iter().enumerate() {
                if val(p) < val(&run[min]) {
                    min = k;
                }
                if val(p) >= val(&run[max]) {
                    max = k;
                }
            }
            let (a, b) = (min.min(max), min.max(max));
            out.push(run[a]);
            if b != a {
                out.push(run[b]);
            }
        }
    }
    out
}

/// Fritsch-Carlson monotone cubic interpolation. For each interval returns
/// `[control1, control2, end]`; x must be increasing. Never overshoots.
pub fn monotone_curve(points: &[(f32, f32)]) -> Vec<[(f32, f32); 3]> {
    let n = points.len();
    if n < 2 {
        return Vec::new();
    }
    let h: Vec<f32> = points.windows(2).map(|w| w[1].0 - w[0].0).collect();
    let d: Vec<f32> = points
        .windows(2)
        .zip(&h)
        .map(|(w, h)| if *h > 0.0 { (w[1].1 - w[0].1) / h } else { 0.0 })
        .collect();
    let mut m = vec![0.0f32; n];
    m[0] = d[0];
    m[n - 1] = d[n - 2];
    for k in 1..n - 1 {
        m[k] = if d[k - 1] * d[k] <= 0.0 {
            0.0
        } else {
            (d[k - 1] + d[k]) / 2.0
        };
    }
    for k in 0..n - 1 {
        if d[k] == 0.0 {
            m[k] = 0.0;
            m[k + 1] = 0.0;
            continue;
        }
        let (mut a, mut b) = (m[k] / d[k], m[k + 1] / d[k]);
        if a < 0.0 {
            m[k] = 0.0;
            a = 0.0;
        }
        if b < 0.0 {
            m[k + 1] = 0.0;
            b = 0.0;
        }
        let s = a * a + b * b;
        if s > 9.0 {
            let t = 3.0 / s.sqrt();
            m[k] = t * a * d[k];
            m[k + 1] = t * b * d[k];
        }
    }
    (0..n - 1)
        .map(|k| {
            let (p0, p1) = (points[k], points[k + 1]);
            if h[k] <= 0.0 {
                return [p0, p1, p1];
            }
            let t = h[k] / 3.0;
            [
                (p0.0 + t, p0.1 + m[k] * t),
                (p1.0 - t, p1.1 - m[k + 1] * t),
                p1,
            ]
        })
        .collect()
}

/// Round axis values from 0 up to at least `max`, in about `count` steps.
/// Steps are 1, 2, 2.5 or 5 x 10^n, or powers of two for `Bytes`.
pub fn nice_ticks(max: f64, unit: Unit, count: usize) -> Vec<f64> {
    let count = count.max(1) as f64;
    let max = if max.is_finite() && max > 0.0 {
        max
    } else {
        1.0
    };
    let raw = max / count;
    let step = match unit {
        Unit::Bytes => 2f64.powf(raw.log2().ceil()).max(1.0),
        _ => {
            let mag = 10f64.powf(raw.log10().floor());
            [1.0, 2.0, 2.5, 5.0, 10.0]
                .iter()
                .map(|m| m * mag)
                .find(|s| *s >= raw * (1.0 - 1e-9))
                .unwrap_or(10.0 * mag)
        }
    };
    let n = (max / step - 1e-9).ceil().max(1.0) as usize;
    (0..=n).map(|k| k as f64 * step).collect()
}

fn num(v: f64) -> String {
    let r = (v * 10.0).round() / 10.0;
    if r.abs() < 100.0 {
        format!("{r:.1}")
    } else {
        format!("{v:.0}")
    }
}

pub fn format_value(v: f64, unit: Unit) -> String {
    match unit {
        Unit::Percent => format!("{v:.0}%"),
        Unit::Bytes => {
            const K: f64 = 1024.0;
            let (div, suffix) = if v >= K * K * K * K {
                (K * K * K * K, "TiB")
            } else if v >= K * K * K {
                (K * K * K, "GiB")
            } else if v >= K * K {
                (K * K, "MiB")
            } else if v >= K {
                (K, "KiB")
            } else {
                return format!("{v:.0} B");
            };
            format!("{} {suffix}", num(v / div))
        }
        Unit::BytesPerSec => {
            if v >= 1e6 {
                format!("{} MB/s", num(v / 1e6))
            } else if v >= 1e3 {
                format!("{} kB/s", num(v / 1e3))
            } else {
                format!("{v:.0} B/s")
            }
        }
    }
}

/// Seconds east of UTC at the Unix time `t`, from the system time zone.
#[cfg(unix)]
pub fn local_offset(t: i64) -> i64 {
    let t = t as libc::time_t;
    // SAFETY: both pointers are valid for the call; `localtime_r` is
    // thread-safe and fully initialises `tm` when it returns non-null.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            0
        } else {
            tm.tm_gmtoff as i64
        }
    }
}

#[cfg(not(unix))]
pub fn local_offset(_t: i64) -> i64 {
    0
}

/// Days since 1970-01-01 to (year, month 1-12, day).
pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = i64::from(if m > 2 { m - 3 } else { m + 9 });
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Axis ticks with labels in the system's local time.
pub fn time_ticks(start: i64, end: i64, tf: Timeframe) -> Vec<(i64, String)> {
    time_ticks_with(start, end, tf, &local_offset)
}

/// As [`time_ticks`], with the UTC offset (seconds east) for a Unix time
/// supplied, so tests don't depend on the machine's zone.
pub fn time_ticks_with(
    start: i64,
    end: i64,
    tf: Timeframe,
    offset: &dyn Fn(i64) -> i64,
) -> Vec<(i64, String)> {
    const DAY: i64 = 86_400;
    if end < start {
        return Vec::new();
    }
    // Local wall-clock "seconds" of a UTC time, and back.
    let local = |t: i64| t + offset(t);
    let utc = |l: i64| {
        let guess = l - offset(start);
        l - offset(guess)
    };
    let first_local = local(start);
    let mut out = Vec::new();
    let mut push = |l: i64, label: String| {
        let t = utc(l);
        if t >= start && t <= end {
            out.push((t, label));
        }
    };
    let hhmm = |l: i64| {
        let s = l.rem_euclid(DAY);
        (s / 3600, s % 3600 / 60)
    };
    match tf {
        Timeframe::Hour | Timeframe::Day => {
            let step = if tf == Timeframe::Hour { 900 } else { 3 * 3600 };
            let mut l = first_local.div_euclid(step) * step;
            let last = local(end);
            while l <= last {
                let (h, m) = hhmm(l);
                push(
                    l,
                    if tf == Timeframe::Hour {
                        format!("{h:02}:{m:02}")
                    } else {
                        format!("{h:02}:00")
                    },
                );
                l += step;
            }
        }
        Timeframe::Week | Timeframe::Month => {
            let last = local(end);
            let mut day = first_local.div_euclid(DAY);
            if tf == Timeframe::Month {
                // Weekly, on Mondays.
                while (day + 4).rem_euclid(7) != 1 {
                    day += 1;
                }
            }
            let stride = if tf == Timeframe::Week { 1 } else { 7 };
            while day * DAY <= last {
                let label = if tf == Timeframe::Week {
                    WEEKDAYS[(day + 4).rem_euclid(7) as usize].to_string()
                } else {
                    let (_, m, d) = civil_from_days(day);
                    format!("{} {d}", MONTHS[m as usize - 1])
                };
                push(day * DAY, label);
                day += stride;
            }
        }
        Timeframe::Year => {
            let last = local(end);
            let (mut y, mut m, _) = civil_from_days(first_local.div_euclid(DAY));
            loop {
                let l = days_from_civil(y, m, 1) * DAY;
                if l > last {
                    break;
                }
                push(l, MONTHS[m as usize - 1].to_string());
                if m == 12 {
                    (y, m) = (y + 1, 1);
                } else {
                    m += 1;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: f64 = 1024.0 * 1024.0 * 1024.0;

    fn node(time: i64) -> NodeRrdRow {
        NodeRrdRow {
            time,
            cpu: None,
            maxcpu: None,
            memused: None,
            memtotal: None,
            memavailable: None,
            arcsize: None,
            netin: None,
            netout: None,
        }
    }

    fn vals(s: &Series) -> Vec<Option<f64>> {
        s.points.iter().map(|p| p.v).collect()
    }

    /// No ZFS: an ARC of zero draws no band.
    #[test]
    fn zero_arc_has_no_band() {
        let row = NodeRrdRow {
            memtotal: Some(64.0 * G),
            memused: Some(20.0 * G),
            arcsize: Some(0.0),
            ..node(1)
        };
        assert!(node_memory(&[row]).band.is_none());
    }

    #[test]
    fn node_memory_mapping() {
        let pve9 = NodeRrdRow {
            memtotal: Some(64.0 * G),
            memavailable: Some(26.0 * G),
            memused: Some(52.0 * G),
            arcsize: Some(14.0 * G),
            ..node(1)
        };
        let d = node_memory(&[pve9]);
        assert_eq!(vals(&d.series[0]), vec![Some(38.0 * G)]);
        assert_eq!(vals(d.band.as_ref().unwrap()), vec![Some(14.0 * G)]);
        assert_eq!(d.limit, Some(64.0 * G));
        assert_eq!(d.unit, Unit::Bytes);

        let arc_only = NodeRrdRow {
            memused: Some(52.0 * G),
            arcsize: Some(14.0 * G),
            ..node(1)
        };
        let d = node_memory(&[arc_only]);
        assert_eq!(vals(&d.series[0]), vec![Some(38.0 * G)]);

        let pve8 = NodeRrdRow {
            memused: Some(52.0 * G),
            memtotal: Some(64.0 * G),
            ..node(1)
        };
        let d = node_memory(&[pve8]);
        assert_eq!(vals(&d.series[0]), vec![Some(52.0 * G)]);
        assert!(d.band.is_none());

        let clamp = NodeRrdRow {
            memtotal: Some(64.0 * G),
            memavailable: Some(4.0 * G),
            arcsize: Some(10.0 * G),
            ..node(1)
        };
        let d = node_memory(&[clamp]);
        assert_eq!(vals(&d.series[0]), vec![Some(60.0 * G)]);
        assert_eq!(vals(d.band.as_ref().unwrap()), vec![Some(4.0 * G)]);
    }

    #[test]
    fn node_memory_limit_is_latest_non_null_total() {
        let rows = [
            NodeRrdRow {
                memtotal: Some(32.0 * G),
                ..node(1)
            },
            NodeRrdRow {
                memtotal: Some(64.0 * G),
                ..node(2)
            },
            node(3),
        ];
        assert_eq!(node_memory(&rows).limit, Some(64.0 * G));
    }

    #[test]
    fn node_cpu_percent() {
        let d = node_cpu(&[NodeRrdRow {
            cpu: Some(0.18),
            ..node(1)
        }]);
        let v = d.series[0].points[0].v.unwrap();
        assert!((v - 18.0).abs() < 1e-9);
        assert_eq!(d.unit, Unit::Percent);
    }

    #[test]
    fn nulls_are_gaps() {
        let rows = [
            NodeRrdRow {
                memused: Some(1.0),
                ..node(10)
            },
            node(20),
            NodeRrdRow {
                memused: Some(3.0),
                ..node(30)
            },
        ];
        let d = node_memory(&rows);
        assert_eq!(vals(&d.series[0]), vec![Some(1.0), None, Some(3.0)]);
        assert_eq!(
            segments(&d.series[0].points),
            vec![vec![(10, 1.0)], vec![(30, 3.0)]]
        );
    }

    #[test]
    fn guest_memory_prefers_memhost() {
        let row = |mem, memhost| GuestRrdRow {
            time: 1,
            cpu: None,
            maxcpu: None,
            mem,
            memhost,
            maxmem: Some(8.0),
            diskread: None,
            diskwrite: None,
            netin: None,
            netout: None,
        };
        let d = guest_memory(&[row(Some(1.0), Some(2.0))]);
        assert_eq!(vals(&d.series[0]), vec![Some(2.0)]);
        let d = guest_memory(&[row(Some(1.0), None)]);
        assert_eq!(vals(&d.series[0]), vec![Some(1.0)]);
        assert_eq!(d.limit, Some(8.0));
    }

    fn pts(n: usize, f: impl Fn(usize) -> Option<f64>) -> Vec<Point> {
        (0..n)
            .map(|i| Point {
                t: i as i64 * 60,
                v: f(i),
            })
            .collect()
    }

    #[test]
    fn downsample_keeps_peaks() {
        let p = pts(10_000, |i| Some(if i == 4321 { 95.0 } else { 10.0 }));
        let d = downsample(&p, 200);
        assert_eq!(d.len(), 200);
        assert!(d.iter().any(|p| p.v == Some(95.0)));
        assert!(d.windows(2).all(|w| w[0].t < w[1].t));
    }

    #[test]
    fn downsample_keeps_gaps() {
        let p = pts(1000, |i| (!(500..510).contains(&i)).then_some(1.0));
        let d = downsample(&p, 100);
        assert!(d.iter().any(|p| p.v.is_none()));
        assert_eq!(segments(&d).len(), 2);
    }

    #[test]
    fn downsample_noop_when_small() {
        let p = pts(50, |i| Some(i as f64));
        assert_eq!(downsample(&p, 200), p);
    }

    #[test]
    fn monotone_no_overshoot() {
        let c = monotone_curve(&[(0.0, 0.0), (1.0, 10.0), (2.0, 10.0), (3.0, 0.0)]);
        assert_eq!(c.len(), 3);
        for seg in &c {
            for (_, y) in seg {
                assert!((0.0..=10.0).contains(y), "y {y} out of range");
            }
        }
        assert_eq!(c[2][2], (3.0, 0.0));
    }

    #[test]
    fn monotone_steep_step_stays_in_range() {
        let c = monotone_curve(&[(0.0, 0.0), (1.0, 0.0), (2.0, 100.0), (3.0, 100.0)]);
        for seg in &c {
            for (_, y) in seg {
                assert!((0.0..=100.0).contains(y));
            }
        }
    }

    #[test]
    fn nice_ticks_bytes() {
        assert_eq!(
            nice_ticks(64.0 * G, Unit::Bytes, 4),
            vec![0.0, 16.0 * G, 32.0 * G, 48.0 * G, 64.0 * G]
        );
    }

    #[test]
    fn nice_ticks_percent() {
        assert_eq!(
            nice_ticks(100.0, Unit::Percent, 4),
            vec![0.0, 25.0, 50.0, 75.0, 100.0]
        );
        let t = nice_ticks(18.0, Unit::Percent, 4);
        assert_eq!(t, vec![0.0, 5.0, 10.0, 15.0, 20.0]);
    }

    #[test]
    fn format_value_units() {
        assert_eq!(format_value(40802189312.0, Unit::Bytes), "38.0 GiB");
        assert_eq!(format_value(2199023255552.0, Unit::Bytes), "2.0 TiB");
        assert_eq!(format_value(250.0 * G, Unit::Bytes), "250 GiB");
        assert_eq!(format_value(4_200_000.0, Unit::BytesPerSec), "4.2 MB/s");
        assert_eq!(format_value(1_500.0, Unit::BytesPerSec), "1.5 kB/s");
        assert_eq!(format_value(18.04, Unit::Percent), "18%");
    }

    // 2026-12-13 00:00:00 UTC is a Sunday.
    const SUN: i64 = 1_797_120_000;

    #[test]
    fn civil_round_trip() {
        assert_eq!(civil_from_days(SUN / 86_400), (2026, 12, 13));
        assert_eq!(days_from_civil(2026, 12, 13), SUN / 86_400);
    }

    #[test]
    fn time_ticks_week_daily() {
        let end = SUN + 12 * 3600;
        let t = time_ticks_with(end - 7 * 86_400, end, Timeframe::Week, &|_| 0);
        assert!((7..=8).contains(&t.len()), "{t:?}");
        let labels: Vec<&str> = t.iter().map(|(_, l)| l.as_str()).collect();
        assert_eq!(labels, ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]);
    }

    #[test]
    fn time_ticks_local_offset_applies() {
        // UTC+2: Monday local midnight is Sunday 22:00 UTC.
        let t = time_ticks_with(SUN, SUN + 86_400, Timeframe::Week, &|_| 7200);
        assert_eq!(t[0], (SUN + 22 * 3600, "Mon".to_string()));
    }

    #[test]
    fn time_ticks_other_frames() {
        let end = SUN + 10 * 3600 + 7 * 60;
        let h = time_ticks_with(end - 3600, end, Timeframe::Hour, &|_| 0);
        assert_eq!(h.first().unwrap().1, "09:15");
        assert_eq!(h.len(), 4);
        let d = time_ticks_with(end - 86_400, end, Timeframe::Day, &|_| 0);
        assert_eq!(d[0].1, "12:00");
        assert!(d.iter().all(|(_, l)| l.ends_with(":00")));
        let m = time_ticks_with(end - 30 * 86_400, end, Timeframe::Month, &|_| 0);
        assert!(m.iter().any(|(_, l)| l == "Dec 7"), "{m:?}");
        let y = time_ticks_with(end - 365 * 86_400, end, Timeframe::Year, &|_| 0);
        assert_eq!(y.len(), 12);
        assert_eq!(y.last().unwrap().1, "Dec");
    }
}
