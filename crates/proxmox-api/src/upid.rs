use serde::Deserialize;

/// A Proxmox task id: `UPID:{node}:{pid}:{pstart}:{starttime}:{type}:{id}:{user}:`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct Upid(pub String);

impl Upid {
    /// The `:`-separated fields after `UPID`, if there are enough of them.
    fn fields(&self) -> Option<Vec<&str>> {
        let mut it = self.0.split(':');
        if it.next()? != "UPID" {
            return None;
        }
        let fields: Vec<&str> = it.collect();
        // node pid pstart starttime type id user, then the trailing empty.
        (fields.len() >= 7).then_some(fields)
    }

    /// The node name (second `:`-separated field), if the UPID is well formed.
    pub fn node(&self) -> Option<&str> {
        let mut it = self.0.split(':');
        if it.next()? != "UPID" {
            return None;
        }
        it.next().filter(|n| !n.is_empty())
    }

    /// The task type (`qmstart`, `vzdump`, …).
    pub fn kind(&self) -> Option<&str> {
        self.fields().map(|f| f[4]).filter(|s| !s.is_empty())
    }

    /// The worker id (a VMID for guest tasks); `None` when empty.
    pub fn id(&self) -> Option<&str> {
        self.fields().map(|f| f[5]).filter(|s| !s.is_empty())
    }

    /// The user (or API token) that started it.
    pub fn user(&self) -> Option<&str> {
        let fields = self.fields()?;
        // The user is everything after the id, less the trailing `:`.
        let start = fields[..6].iter().map(|f| f.len() + 1).sum::<usize>() + "UPID:".len();
        let user = self.0[start..]
            .strip_suffix(':')
            .unwrap_or(&self.0[start..]);
        (!user.is_empty()).then_some(user)
    }

    /// The start time (Unix seconds, hex in the UPID).
    pub fn starttime(&self) -> Option<i64> {
        let fields = self.fields()?;
        i64::from_str_radix(fields[3], 16).ok()
    }
}
