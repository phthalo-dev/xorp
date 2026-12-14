//! Lenient models for the Proxmox VE API (`/api2/json`) responses.
use std::net::IpAddr;

use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::upid::Upid;

#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("response has no usable `data`")]
    MissingData,
}

// ---- lenient scalar helpers -------------------------------------------------

/// A JSON number or numeric string.
#[derive(Deserialize)]
#[serde(untagged)]
enum Num {
    U(u64),
    I(i64),
    F(f64),
    S(String),
}

/// Target types for `de_num`.
pub(crate) trait FromNum: Sized {
    fn from_f64(v: f64) -> Option<Self>;
    fn from_u64(v: u64) -> Option<Self>;
    fn from_i64(v: i64) -> Option<Self>;
    fn from_str(s: &str) -> Option<Self>;
}

macro_rules! int_num {
    ($t:ty) => {
        impl FromNum for $t {
            fn from_f64(v: f64) -> Option<Self> {
                if !v.is_finite() || v.fract() != 0.0 {
                    return None;
                }
                // `MAX as f64` rounds up to a power of two, so use `<`.
                (v >= <$t>::MIN as f64 && v < <$t>::MAX as f64).then(|| v as $t)
            }
            fn from_u64(v: u64) -> Option<Self> {
                <$t>::try_from(v).ok()
            }
            fn from_i64(v: i64) -> Option<Self> {
                <$t>::try_from(v).ok()
            }
            fn from_str(s: &str) -> Option<Self> {
                let s = s.trim();
                s.parse()
                    .ok()
                    .or_else(|| s.parse::<f64>().ok().and_then(Self::from_f64))
            }
        }
    };
}
int_num!(u32);
int_num!(u64);
int_num!(i64);

/// Only finite values: a numeric string like "NaN" or "inf" parses as f64
/// but is no number to show.
impl FromNum for f64 {
    fn from_f64(v: f64) -> Option<Self> {
        Some(v).filter(|v| v.is_finite())
    }
    fn from_u64(v: u64) -> Option<Self> {
        Some(v as f64)
    }
    fn from_i64(v: i64) -> Option<Self> {
        Some(v as f64)
    }
    fn from_str(s: &str) -> Option<Self> {
        s.trim().parse().ok().and_then(Self::from_f64)
    }
}

fn convert<T: FromNum, E: serde::de::Error>(n: Num) -> Result<T, E> {
    let r = match &n {
        Num::U(v) => T::from_u64(*v),
        Num::I(v) => T::from_i64(*v),
        Num::F(v) => T::from_f64(*v),
        Num::S(s) => T::from_str(s),
    };
    r.ok_or_else(|| E::custom("not a valid number"))
}

/// Accepts an integer, a float or a numeric string. Use with
/// `#[serde(deserialize_with = "de_num")]` for required numbers.
pub(crate) fn de_num<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: FromNum,
{
    convert::<T, D::Error>(Num::deserialize(d)?)
}

/// Optional variant of `de_num`; `null` and absent give `None`.
pub(crate) fn de_opt_num<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: FromNum,
{
    match Option::<Num>::deserialize(d)? {
        None => Ok(None),
        Some(n) => convert::<T, D::Error>(n).map(Some),
    }
}

/// Display-only numbers: anything unconvertible becomes `None` instead of failing the entry.
fn de_lenient<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: FromNum,
{
    let v = Option::<Value>::deserialize(d)?;
    Ok(v.and_then(|v| serde_json::from_value::<Num>(v).ok())
        .and_then(|n| convert::<T, serde::de::value::Error>(n).ok()))
}

/// Like `de_lenient` for CPU counts: fractional values (LXC `cpulimit`) round up.
fn de_lenient_cpus<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    let v = Option::<Value>::deserialize(d)?;
    let f = match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    Ok(
        f.filter(|f| f.is_finite() && *f >= 0.0 && f.ceil() < u32::MAX as f64)
            .map(|f| f.ceil() as u32),
    )
}

/// `1`, `true`, `"1"` and `"true"` are true; everything else is false.
fn de_flag<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(match Option::<Value>::deserialize(d)? {
        Some(Value::Bool(b)) => b,
        Some(Value::Number(n)) => n.as_f64() == Some(1.0),
        Some(Value::String(s)) => s == "1" || s.eq_ignore_ascii_case("true"),
        _ => false,
    })
}

/// Like `de_flag`, but absent or `null` is `None` (not known), not false.
fn de_opt_flag<'de, D: Deserializer<'de>>(d: D) -> Result<Option<bool>, D::Error> {
    Ok(match Option::<Value>::deserialize(d)? {
        None | Some(Value::Null) => None,
        Some(v) => Some(de_flag(v).unwrap_or(false)),
    })
}

fn data(json: &str) -> Result<Value, ParseError> {
    let mut v: Value = serde_json::from_str(json)?;
    match v.get_mut("data") {
        Some(d) if !d.is_null() => Ok(d.take()),
        _ => Err(ParseError::MissingData),
    }
}

fn data_array(json: &str) -> Result<Vec<Value>, ParseError> {
    match data(json)? {
        Value::Array(a) => Ok(a),
        _ => Err(ParseError::MissingData),
    }
}

// ---- /cluster/resources -----------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GuestKind {
    Qemu,
    Lxc,
}

impl GuestKind {
    /// The API path segment: `qemu` or `lxc`.
    pub fn path(self) -> &'static str {
        match self {
            GuestKind::Qemu => "qemu",
            GuestKind::Lxc => "lxc",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub enum Resource {
    Node {
        node: String,
        status: String,
        cpu: Option<f64>,
        maxcpu: Option<u32>,
        mem: Option<u64>,
        maxmem: Option<u64>,
        /// Seconds since boot.
        uptime: Option<u64>,
    },
    Guest {
        kind: GuestKind,
        vmid: u32,
        node: String,
        name: Option<String>,
        status: String,
        template: bool,
        cpu: Option<f64>,
        maxcpu: Option<u32>,
        mem: Option<u64>,
        maxmem: Option<u64>,
        /// What the guest costs the host (PVE 9); `mem` is the in-guest figure.
        memhost: Option<u64>,
        disk: Option<u64>,
        maxdisk: Option<u64>,
        /// Cumulative byte counters; a rate needs two polls.
        netin: Option<u64>,
        netout: Option<u64>,
    },
    Storage {
        node: String,
        storage: String,
        plugintype: Option<String>,
        disk: Option<u64>,
        maxdisk: Option<u64>,
        status: Option<String>,
    },
    Other,
}

#[derive(Deserialize)]
struct RawResource {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    node: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    storage: Option<String>,
    #[serde(default)]
    plugintype: Option<String>,
    #[serde(default, deserialize_with = "de_opt_num")]
    vmid: Option<u32>,
    #[serde(default, deserialize_with = "de_lenient")]
    cpu: Option<f64>,
    #[serde(default, deserialize_with = "de_lenient_cpus")]
    maxcpu: Option<u32>,
    #[serde(default, deserialize_with = "de_lenient")]
    mem: Option<u64>,
    #[serde(default, deserialize_with = "de_lenient")]
    maxmem: Option<u64>,
    #[serde(default, deserialize_with = "de_lenient")]
    disk: Option<u64>,
    #[serde(default, deserialize_with = "de_lenient")]
    maxdisk: Option<u64>,
    #[serde(default, deserialize_with = "de_lenient")]
    memhost: Option<u64>,
    #[serde(default, deserialize_with = "de_lenient")]
    netin: Option<u64>,
    #[serde(default, deserialize_with = "de_lenient")]
    netout: Option<u64>,
    #[serde(default, deserialize_with = "de_lenient")]
    uptime: Option<u64>,
    #[serde(default, deserialize_with = "de_flag")]
    template: bool,
}

impl RawResource {
    fn into_resource(self) -> Option<Resource> {
        match self.kind.as_str() {
            "node" => Some(Resource::Node {
                node: self.node?,
                status: self.status.unwrap_or_default(),
                cpu: self.cpu,
                maxcpu: self.maxcpu,
                mem: self.mem,
                maxmem: self.maxmem,
                uptime: self.uptime,
            }),
            "qemu" | "lxc" => Some(Resource::Guest {
                kind: if self.kind == "qemu" {
                    GuestKind::Qemu
                } else {
                    GuestKind::Lxc
                },
                vmid: self.vmid?,
                node: self.node?,
                name: self.name,
                status: self.status.unwrap_or_default(),
                template: self.template,
                cpu: self.cpu,
                maxcpu: self.maxcpu,
                mem: self.mem,
                maxmem: self.maxmem,
                memhost: self.memhost,
                disk: self.disk,
                maxdisk: self.maxdisk,
                netin: self.netin,
                netout: self.netout,
            }),
            "storage" => Some(Resource::Storage {
                node: self.node?,
                storage: self.storage?,
                plugintype: self.plugintype,
                disk: self.disk,
                maxdisk: self.maxdisk,
                status: self.status,
            }),
            _ => Some(Resource::Other),
        }
    }
}

/// Parses `/cluster/resources`; entries that fail to decode are skipped.
pub fn parse_resources(json: &str) -> Result<Vec<Resource>, ParseError> {
    Ok(data_array(json)?
        .into_iter()
        .filter_map(|v| {
            serde_json::from_value::<RawResource>(v)
                .ok()?
                .into_resource()
        })
        .collect())
}

// ---- RRD history and storage content -----------------------------------------

/// The `timeframe` of an `rrddata` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Timeframe {
    Hour,
    Day,
    Week,
    Month,
    Year,
}

impl Timeframe {
    pub const ALL: [Timeframe; 5] = [
        Timeframe::Hour,
        Timeframe::Day,
        Timeframe::Week,
        Timeframe::Month,
        Timeframe::Year,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Timeframe::Hour => "hour",
            Timeframe::Day => "day",
            Timeframe::Week => "week",
            Timeframe::Month => "month",
            Timeframe::Year => "year",
        }
    }
}

/// Defines an RRD row (public, `time` required) with its wire twin (`time`
/// optional, so rows without one are skipped) and the sorted parser. Every
/// value is a lenient number: `null`, absent or odd values are gaps.
macro_rules! rrd_row {
    ($(#[$meta:meta])* $row:ident, $raw:ident, $parse:ident { $($f:ident),* $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq)]
        pub struct $row {
            pub time: i64,
            $(pub $f: Option<f64>,)*
        }

        #[derive(Deserialize)]
        struct $raw {
            #[serde(default, deserialize_with = "de_opt_num")]
            time: Option<i64>,
            $(#[serde(default, deserialize_with = "de_lenient")] $f: Option<f64>,)*
        }

        /// Rows sorted by `time`; rows without a `time` are skipped.
        pub fn $parse(json: &str) -> Result<Vec<$row>, ParseError> {
            let mut rows: Vec<$row> = data_array(json)?
                .into_iter()
                .filter_map(|v| serde_json::from_value::<$raw>(v).ok())
                .filter_map(|r| Some($row { time: r.time?, $($f: r.$f),* }))
                .collect();
            rows.sort_by_key(|r| r.time);
            Ok(rows)
        }
    };
}

rrd_row!(
    /// One `/nodes/{node}/rrddata` row.
    NodeRrdRow,
    RawNodeRrdRow,
    parse_node_rrd {
        cpu,
        maxcpu,
        memused,
        memtotal,
        memavailable,
        arcsize,
        netin,
        netout
    }
);
rrd_row!(
    /// One `/nodes/{node}/storage/{storage}/rrddata` row.
    StorageRrdRow,
    RawStorageRrdRow,
    parse_storage_rrd { used, total }
);
rrd_row!(
    /// One `/nodes/{node}/{qemu|lxc}/{vmid}/rrddata` row.
    GuestRrdRow,
    RawGuestRrdRow,
    parse_guest_rrd {
        cpu,
        maxcpu,
        mem,
        memhost,
        maxmem,
        diskread,
        diskwrite,
        netin,
        netout
    }
);

/// One volume of `/nodes/{node}/storage/{storage}/content`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct StorageVolume {
    pub volid: String,
    #[serde(default, deserialize_with = "de_lenient")]
    pub vmid: Option<u32>,
    #[serde(default)]
    pub content: String,
    #[serde(default, deserialize_with = "de_lenient")]
    pub size: Option<u64>,
    #[serde(default, deserialize_with = "de_lenient")]
    pub used: Option<u64>,
}

/// Parses `/nodes/{node}/storage/{storage}/content`; entries without a
/// `volid` are skipped.
pub fn parse_storage_content(json: &str) -> Result<Vec<StorageVolume>, ParseError> {
    Ok(data_array(json)?
        .into_iter()
        .filter_map(|v| serde_json::from_value::<StorageVolume>(v).ok())
        .collect())
}

// ---- /cluster/status --------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ClusterNode {
    pub name: String,
    pub ip: Option<String>,
    pub local: bool,
    pub online: bool,
}

/// Cluster membership vote count, from the `type == "cluster"` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quorum {
    pub nodes: u32,
    pub quorate: bool,
}

/// `/cluster/status`: the member nodes, and quorum when clustered.
#[derive(Debug, Clone, PartialEq)]
pub struct ClusterStatus {
    pub nodes: Vec<ClusterNode>,
    pub quorum: Option<Quorum>,
}

#[derive(Deserialize)]
struct RawClusterEntry {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    ip: Option<String>,
    #[serde(default, deserialize_with = "de_flag")]
    local: bool,
    #[serde(default, deserialize_with = "de_flag")]
    online: bool,
    #[serde(default, deserialize_with = "de_lenient")]
    nodes: Option<u32>,
    #[serde(default, deserialize_with = "de_opt_flag")]
    quorate: Option<bool>,
}

/// Parses `/cluster/status`: `type == "node"` entries become nodes, and the
/// `type == "cluster"` entry (absent when standalone) gives the quorum,
/// if it carries both `nodes` and `quorate`.
pub fn parse_cluster_status(json: &str) -> Result<ClusterStatus, ParseError> {
    let entries: Vec<RawClusterEntry> = data_array(json)?
        .into_iter()
        .filter_map(|v| serde_json::from_value::<RawClusterEntry>(v).ok())
        .collect();
    let quorum = entries.iter().find(|e| e.kind == "cluster").and_then(|e| {
        Some(Quorum {
            nodes: e.nodes?,
            quorate: e.quorate?,
        })
    });
    let nodes = entries
        .into_iter()
        .filter(|e| e.kind == "node")
        .filter_map(|e| {
            Some(ClusterNode {
                name: e.name?,
                ip: e.ip,
                local: e.local,
                online: e.online,
            })
        })
        .collect();
    Ok(ClusterStatus { nodes, quorum })
}

// ---- node disks -------------------------------------------------------------

/// One pool of `/nodes/{node}/disks/zfs`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ZfsPool {
    pub name: String,
    pub health: String,
}

/// Parses `/nodes/{node}/disks/zfs`; entries without a name and health are skipped.
pub fn parse_zfs_pools(json: &str) -> Result<Vec<ZfsPool>, ParseError> {
    Ok(data_array(json)?
        .into_iter()
        .filter_map(|v| serde_json::from_value::<ZfsPool>(v).ok())
        .collect())
}

/// One disk of `/nodes/{node}/disks/list`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Disk {
    pub devpath: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub health: Option<String>,
}

/// Parses `/nodes/{node}/disks/list`; entries without a `devpath` are skipped.
pub fn parse_disks(json: &str) -> Result<Vec<Disk>, ParseError> {
    Ok(data_array(json)?
        .into_iter()
        .filter_map(|v| serde_json::from_value::<Disk>(v).ok())
        .collect())
}

// ---- tasks ------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TaskSummary {
    pub upid: Upid,
    pub node: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub id: Option<String>,
    pub user: String,
    #[serde(deserialize_with = "de_num")]
    pub starttime: i64,
    #[serde(default, deserialize_with = "de_opt_num")]
    pub endtime: Option<i64>,
    #[serde(default)]
    pub status: Option<String>,
}

/// Parses `/cluster/tasks`; malformed entries are skipped. An empty `id` becomes `None`.
pub fn parse_cluster_tasks(json: &str) -> Result<Vec<TaskSummary>, ParseError> {
    Ok(data_array(json)?
        .into_iter()
        .filter_map(|v| serde_json::from_value::<TaskSummary>(v).ok())
        .map(|mut t| {
            t.id = t.id.filter(|s| !s.is_empty());
            t
        })
        .collect())
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TaskStatus {
    pub running: bool,
    pub exitstatus: Option<String>,
}

#[derive(Deserialize)]
struct RawTaskStatus {
    status: String,
    #[serde(default)]
    exitstatus: Option<String>,
}

pub fn parse_task_status(json: &str) -> Result<TaskStatus, ParseError> {
    let raw: RawTaskStatus = serde_json::from_value(data(json)?)?;
    Ok(TaskStatus {
        running: raw.status == "running",
        exitstatus: raw.exitstatus,
    })
}

#[derive(Deserialize)]
struct LogLine {
    t: String,
}

pub fn parse_task_log(json: &str) -> Result<Vec<String>, ParseError> {
    Ok(data_array(json)?
        .into_iter()
        .filter_map(|v| serde_json::from_value::<LogLine>(v).ok())
        .map(|l| l.t)
        .collect())
}

// ---- version / upid ---------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Version {
    pub version: String,
    #[serde(default)]
    pub release: Option<String>,
}

pub fn parse_version(json: &str) -> Result<Version, ParseError> {
    Ok(serde_json::from_value(data(json)?)?)
}

pub fn parse_upid_response(json: &str) -> Result<Upid, ParseError> {
    Ok(serde_json::from_value(data(json)?)?)
}

// ---- guest detail -----------------------------------------------------------

/// `status/current` of a guest.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct GuestStatus {
    pub status: String,
    #[serde(default, deserialize_with = "de_lenient")]
    pub uptime: Option<u64>,
    #[serde(default, deserialize_with = "de_lenient")]
    pub cpu: Option<f64>,
    #[serde(default, deserialize_with = "de_lenient_cpus")]
    pub cpus: Option<u32>,
    #[serde(default, deserialize_with = "de_lenient")]
    pub mem: Option<u64>,
    #[serde(default, deserialize_with = "de_lenient")]
    pub maxmem: Option<u64>,
    /// The QEMU guest agent is enabled in the config.
    #[serde(default, deserialize_with = "de_flag")]
    pub agent: bool,
}

pub fn parse_guest_status(json: &str) -> Result<GuestStatus, ParseError> {
    Ok(serde_json::from_value(data(json)?)?)
}

/// One network interface of a guest and its parseable addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestInterface {
    pub name: String,
    pub addrs: Vec<IpAddr>,
}

/// Parses the QEMU guest agent's `network-get-interfaces`
/// (`data.result[].ip-addresses[]."ip-address"`). Unparseable addresses are skipped.
pub fn parse_agent_interfaces(json: &str) -> Result<Vec<GuestInterface>, ParseError> {
    let d = data(json)?;
    let result = match d.get("result") {
        Some(Value::Array(a)) => a,
        _ => return Err(ParseError::MissingData),
    };
    Ok(result
        .iter()
        .filter_map(|i| {
            let name = i.get("name")?.as_str()?.to_string();
            let addrs = i
                .get("ip-addresses")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|a| a.get("ip-address")?.as_str()?.trim().parse().ok())
                        .collect()
                })
                .unwrap_or_default();
            Some(GuestInterface { name, addrs })
        })
        .collect())
}

/// Parses an LXC container's `interfaces` (`name`, `inet`, `inet6`, the
/// addresses carrying a `/prefix`). Unparseable addresses are skipped.
pub fn parse_lxc_interfaces(json: &str) -> Result<Vec<GuestInterface>, ParseError> {
    Ok(data_array(json)?
        .iter()
        .filter_map(|i| {
            let name = i.get("name")?.as_str()?.to_string();
            let addrs = ["inet", "inet6"]
                .iter()
                .filter_map(|k| i.get(k)?.as_str())
                .filter_map(|a| a.split('/').next()?.trim().parse().ok())
                .collect();
            Some(GuestInterface { name, addrs })
        })
        .collect())
}

/// A guest's configuration in the server's key order, without the digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestConfig {
    pub digest: String,
    pub entries: Vec<(String, String)>,
}

/// A JSON object read as its pairs in document order.
struct Pairs(Vec<(String, Value)>);

impl<'de> Deserialize<'de> for Pairs {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Pairs;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut m: A) -> Result<Pairs, A::Error> {
                let mut pairs = Vec::new();
                while let Some(entry) = m.next_entry::<String, Value>()? {
                    pairs.push(entry);
                }
                Ok(Pairs(pairs))
            }
        }
        d.deserialize_map(V)
    }
}

/// A config or pending value as display text.
fn value_text(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(if *b { "1" } else { "0" }.to_string()),
        other => Some(other.to_string()),
    }
}

pub fn parse_guest_config(json: &str) -> Result<GuestConfig, ParseError> {
    #[derive(Deserialize)]
    struct Envelope {
        data: Option<Pairs>,
    }
    let Pairs(pairs) = serde_json::from_str::<Envelope>(json)?
        .data
        .ok_or(ParseError::MissingData)?;
    let mut digest = String::new();
    let mut entries = Vec::new();
    for (key, value) in pairs {
        let Some(text) = value_text(&value) else {
            continue;
        };
        if key == "digest" {
            digest = text;
        } else {
            entries.push((key, text));
        }
    }
    Ok(GuestConfig { digest, entries })
}

/// One line of `pending`: the current value and the value waiting for a restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingEntry {
    pub key: String,
    pub value: Option<String>,
    pub pending: Option<String>,
    pub delete: bool,
}

pub fn parse_guest_pending(json: &str) -> Result<Vec<PendingEntry>, ParseError> {
    Ok(data_array(json)?
        .iter()
        .filter_map(|e| {
            Some(PendingEntry {
                key: e.get("key")?.as_str()?.to_string(),
                value: e.get("value").and_then(value_text),
                pending: e.get("pending").and_then(value_text),
                // 1 = delete pending, 2 = forced.
                delete: match e.get("delete") {
                    Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0),
                    Some(Value::Bool(b)) => *b,
                    Some(Value::String(s)) => !s.is_empty() && s != "0",
                    _ => false,
                },
            })
        })
        .collect())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub name: String,
    pub parent: Option<String>,
    pub snaptime: Option<i64>,
    pub description: String,
    pub vmstate: bool,
}

#[derive(Deserialize)]
struct RawSnapshot {
    name: String,
    #[serde(default)]
    parent: Option<String>,
    #[serde(default, deserialize_with = "de_lenient")]
    snaptime: Option<i64>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default, deserialize_with = "de_flag")]
    vmstate: bool,
}

/// Parses a snapshot list. The pseudo-snapshot `current` is dropped; its
/// `parent` (the snapshot the guest is running on) is returned alongside.
pub fn parse_snapshots(json: &str) -> Result<(Vec<Snapshot>, Option<String>), ParseError> {
    let mut current = None;
    let mut snapshots = Vec::new();
    for v in data_array(json)? {
        let Ok(raw) = serde_json::from_value::<RawSnapshot>(v) else {
            continue;
        };
        if raw.name == "current" {
            current = raw.parent.filter(|p| !p.is_empty());
        } else {
            snapshots.push(Snapshot {
                name: raw.name,
                parent: raw.parent.filter(|p| !p.is_empty()),
                snaptime: raw.snaptime,
                description: raw.description.unwrap_or_default(),
                vmstate: raw.vmstate,
            });
        }
    }
    Ok((snapshots, current))
}

/// A config change: keys to set and keys to delete, guarded by the digest
/// of the config it was made against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigEdit {
    pub digest: String,
    pub set: Vec<(String, String)>,
    pub delete: Vec<String>,
}

/// What applying a [`ConfigEdit`] returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigApplied {
    /// Applied synchronously (LXC).
    Done,
    /// Applied by a task (QEMU).
    Task(Upid),
}
