use serde::Deserialize;

/// A Proxmox task id: `UPID:{node}:{pid}:{pstart}:{starttime}:{type}:{id}:{user}:`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct Upid(pub String);

impl Upid {
    /// The node name (second `:`-separated field), if the UPID is well formed.
    pub fn node(&self) -> Option<&str> {
        let mut it = self.0.split(':');
        if it.next()? != "UPID" {
            return None;
        }
        it.next().filter(|n| !n.is_empty())
    }
}
