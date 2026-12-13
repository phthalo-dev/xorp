//! Lenient models for the Proxmox VE API (`/api2/json`) responses.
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
    },
    Guest {
        kind: GuestKind,
        vmid: u32,
        node: String,
        name: Option<String>,
        status: String,
        template: bool,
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

// ---- /cluster/status --------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ClusterNode {
    pub name: String,
    pub ip: Option<String>,
    pub local: bool,
    pub online: bool,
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
}

/// Parses `/cluster/status`, keeping only `type == "node"` entries.
pub fn parse_cluster_status(json: &str) -> Result<Vec<ClusterNode>, ParseError> {
    Ok(data_array(json)?
        .into_iter()
        .filter_map(|v| serde_json::from_value::<RawClusterEntry>(v).ok())
        .filter(|e| e.kind == "node")
        .filter_map(|e| {
            Some(ClusterNode {
                name: e.name?,
                ip: e.ip,
                local: e.local,
                online: e.online,
            })
        })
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
