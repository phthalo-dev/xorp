//! A guest overview's Config section.
//!
//! [`ConfigForm`] is the pure model: the named fields (name or hostname,
//! cores, memory in MiB, start at boot, description), then every other
//! key as a raw row (disks and network devices read-only). It knows what
//! changed ([`ConfigForm::edit`]) and how to carry the user's changes onto
//! a config that changed on the server ([`ConfigForm::rebase`]).
//!
//! [`ConfigSection`] draws it. Save is explicit and sends the config's
//! digest: if the config changed on the server meanwhile, Proxmox refuses
//! it, the section reloads, rebases the user's edits onto the new config
//! and says so. While the save (or its QEMU task) runs, the guest is busy
//! and Save is off; once it is through, the config is loaded again.

use std::collections::BTreeMap;

use gpui::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled,
    Subscription, Task, Window, div, prelude::FluentBuilder, px,
};
use proxmox_api::{
    ApiError, ConfigApplied, ConfigEdit, GuestConfig, GuestKind, PendingEntry, Upid,
};

use crate::guest_detail::{DetailData, DetailKind};
use crate::keymap::{DiscardConfig, GUEST_CONFIG_CONTEXT, SaveConfig};
use crate::servers::{Servers, ServersEvent, TaskOutcome};
use crate::text_input::TextInput;
use crate::theme::{ActiveThemeExt, TerminalTheme};

/// The copy table's conflict text.
pub const CONFLICT_TEXT: &str =
    "The config changed on the server. Your edits were kept; review and save again.";
/// Why Save is off for a config the server gave no digest for.
pub const NO_DIGEST_TEXT: &str = "The server sent no config digest. Reload with ⌘⇧R to save.";
/// Why Save is off while the guest is busy.
pub const BUSY_TEXT: &str = "The guest is busy until its task ends.";
/// Local validation: cores.
pub const CORES_INVALID: &str = "Enter a whole number, 1 or more.";
/// Local validation: memory.
pub const MEMORY_INVALID: &str = "Enter a whole number of MiB, 16 or more.";
/// Local validation: a field the config has can't be emptied here.
pub const REQUIRED: &str = "Required.";
/// Local validation: a raw row's value can't be emptied (Remove deletes).
pub const RAW_EMPTY: &str = "Enter a value, or Remove the row.";

/// A named field of the form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Field {
    /// QEMU `name`, LXC `hostname`.
    Name,
    Cores,
    /// MiB.
    Memory,
    OnBoot,
    Description,
}

impl Field {
    pub const ALL: [Field; 5] = [
        Field::Name,
        Field::Cores,
        Field::Memory,
        Field::OnBoot,
        Field::Description,
    ];

    /// Its config key for a guest of `kind`.
    pub fn key(self, kind: GuestKind) -> &'static str {
        match self {
            Field::Name => match kind {
                GuestKind::Qemu => "name",
                GuestKind::Lxc => "hostname",
            },
            Field::Cores => "cores",
            Field::Memory => "memory",
            Field::OnBoot => "onboot",
            Field::Description => "description",
        }
    }

    pub fn label(self, kind: GuestKind) -> &'static str {
        match self {
            Field::Name => match kind {
                GuestKind::Qemu => "Name",
                GuestKind::Lxc => "Hostname",
            },
            Field::Cores => "Cores",
            Field::Memory => "Memory",
            Field::OnBoot => "Start at boot",
            Field::Description => "Description",
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// One config key outside the named fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawRow {
    pub key: String,
    pub value: String,
    /// Disks, network devices and the like are shown, never edited here.
    pub editable: bool,
}

/// Whether `key` is shown read-only: disks, mount points, unused volumes
/// and network devices (`scsi0`, `mp1`, `net0`…), and a few more.
pub fn read_only_key(key: &str) -> bool {
    const PREFIXES: [&str; 7] = ["scsi", "virtio", "sata", "ide", "mp", "unused", "net"];
    if matches!(key, "efidisk0" | "tpmstate0" | "rootfs" | "digest") {
        return true;
    }
    let digits = key.trim_start_matches(|c: char| c.is_ascii_lowercase());
    let prefix = &key[..key.len() - digits.len()];
    PREFIXES.contains(&prefix) && !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// Whether `key` is shaped like a config key: a lowercase letter, then
/// lowercase letters, digits, `_` or `-`.
fn key_shaped(key: &str) -> bool {
    key.starts_with(|c: char| c.is_ascii_lowercase())
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// The config edit form over one config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigForm {
    pub kind: GuestKind,
    /// The config it was built from; its digest goes with the edit.
    base: GuestConfig,
    pending: Vec<PendingEntry>,
    /// The named fields' text, by [`Field`] (onboot: `"1"` or `"0"`).
    values: [String; 5],
    pub raw: Vec<RawRow>,
}

impl ConfigForm {
    /// The form for `config` of a guest of `kind`, with nothing changed.
    pub fn from(kind: GuestKind, config: &GuestConfig, pending: &[PendingEntry]) -> ConfigForm {
        let get = |key: &str| {
            config
                .entries
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        };
        let values = Field::ALL.map(|field| match field {
            Field::OnBoot => {
                if get("onboot").as_deref() == Some("1") {
                    "1".to_owned()
                } else {
                    "0".to_owned()
                }
            }
            field => get(field.key(kind)).unwrap_or_default(),
        });
        let raw = config
            .entries
            .iter()
            .filter(|(k, _)| field_of(kind, k).is_none())
            .map(|(key, value)| RawRow {
                key: key.clone(),
                value: value.clone(),
                editable: !read_only_key(key),
            })
            .collect();
        ConfigForm {
            kind,
            base: config.clone(),
            pending: pending.to_vec(),
            values,
            raw,
        }
    }

    /// Key `key`'s value in the config the form was built from.
    fn base_value(&self, key: &str) -> Option<&str> {
        self.base
            .entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// `field`'s value as sent: trimmed, except the description.
    fn out(&self, field: Field) -> &str {
        let value = self.value(field);
        match field {
            Field::Description => value,
            _ => value.trim(),
        }
    }

    /// Whether the user changed `field`. The description is compared as
    /// its one-line field gives it back, so showing it never dirties it.
    pub fn changed(&self, field: Field) -> bool {
        let base = self.base_value(field.key(self.kind));
        match field {
            Field::OnBoot => (base == Some("1")) != self.onboot(),
            Field::Description => {
                let base = base.unwrap_or_default();
                base != self.out(field)
                    && description_from(&description_shown(base)) != self.out(field)
            }
            field => base.unwrap_or_default() != self.out(field),
        }
    }

    /// The config as the form now says it would be: what a save of it
    /// leaves on the server (digest kept from the base).
    fn as_config(&self) -> GuestConfig {
        let mut entries = Vec::new();
        for field in Field::ALL {
            let value = self.out(field);
            let key = field.key(self.kind);
            if !value.is_empty()
                && (field != Field::OnBoot || self.base_value(key).is_some() || self.onboot())
            {
                entries.push((key.to_owned(), value.to_owned()));
            }
        }
        entries.extend(self.raw.iter().map(|r| (r.key.clone(), r.value.clone())));
        GuestConfig {
            digest: self.base.digest.clone(),
            entries,
        }
    }

    /// After a save of `sent` went through: the form over `fresh`, with
    /// only the changes made since `sent` was saved put back on top.
    pub fn rebase_since(
        &self,
        sent: &ConfigForm,
        fresh: &GuestConfig,
        pending: &[PendingEntry],
    ) -> ConfigForm {
        let since = ConfigForm {
            base: sent.as_config(),
            ..self.clone()
        };
        since.rebase(fresh, pending)
    }

    /// The editable raw rows the user changed or added.
    fn changed_raw(&self) -> impl Iterator<Item = &RawRow> {
        self.raw
            .iter()
            .filter(|r| r.editable && self.base_value(&r.key) != Some(r.value.as_str()))
    }

    /// The config's raw keys the user removed.
    fn removed_raw(&self) -> impl Iterator<Item = &str> {
        self.base
            .entries
            .iter()
            .map(|(k, _)| k.as_str())
            .filter(|k| field_of(self.kind, k).is_none() && !read_only_key(k))
            .filter(|k| !self.raw.iter().any(|r| r.key == *k))
    }

    /// The config it was built from.
    pub fn base(&self) -> &GuestConfig {
        &self.base
    }

    pub fn pending(&self) -> &[PendingEntry] {
        &self.pending
    }

    pub fn value(&self, field: Field) -> &str {
        &self.values[field.index()]
    }

    pub fn set_value(&mut self, field: Field, value: &str) {
        value.clone_into(&mut self.values[field.index()]);
    }

    pub fn onboot(&self) -> bool {
        self.value(Field::OnBoot) == "1"
    }

    pub fn set_onboot(&mut self, on: bool) {
        self.set_value(Field::OnBoot, if on { "1" } else { "0" });
    }

    /// Sets raw row `key`'s value, if it is there and editable.
    pub fn set_raw(&mut self, key: &str, value: &str) {
        if let Some(row) = self.raw.iter_mut().find(|r| r.key == key && r.editable) {
            value.clone_into(&mut row.value);
        }
    }

    /// Removes editable raw row `key`.
    pub fn remove_raw(&mut self, key: &str) {
        self.raw.retain(|r| r.key != key || !r.editable);
    }

    /// Adds raw row `key` = `value`; `Err` says why it can't be added.
    pub fn add_raw(&mut self, key: &str, value: &str) -> Result<(), &'static str> {
        let key = key.trim();
        if key.is_empty() {
            return Err("Enter a key.");
        }
        if value.trim().is_empty() {
            return Err("Enter a value.");
        }
        if !key_shaped(key) {
            return Err("A key is a lowercase letter, then letters, digits, _ or -.");
        }
        if read_only_key(key) {
            return Err("Disks and network devices can't be added here.");
        }
        if field_of(self.kind, key).is_some() {
            return Err("That key has its own field above.");
        }
        if self.raw.iter().any(|r| r.key == key) {
            return Err("That key is already there.");
        }
        self.raw.push(RawRow {
            key: key.to_owned(),
            value: value.to_owned(),
            editable: true,
        });
        Ok(())
    }

    /// What Save sends: only the changed keys, and the removed raw rows.
    /// `None` when nothing changed.
    pub fn edit(&self) -> Option<ConfigEdit> {
        let mut set = Vec::new();
        let mut delete = Vec::new();
        for field in Field::ALL.into_iter().filter(|&f| self.changed(f)) {
            let key = field.key(self.kind).to_owned();
            match self.out(field) {
                // Only the description is deleted by emptying it; the other
                // fields refuse it ([`Self::errors`]).
                "" if field == Field::Description => delete.push(key),
                "" => {}
                value => set.push((key, value.to_owned())),
            }
        }
        // An emptied row is refused ([`Self::raw_errors`]); only Remove
        // deletes.
        for row in self.changed_raw().filter(|r| !r.value.is_empty()) {
            set.push((row.key.clone(), row.value.clone()));
        }
        delete.extend(self.removed_raw().map(str::to_owned));
        (!set.is_empty() || !delete.is_empty()).then(|| ConfigEdit {
            digest: self.base.digest.clone(),
            set,
            delete,
        })
    }

    /// The fields whose changed value is invalid, and why. Unchanged values
    /// are never refused (whatever the server holds).
    pub fn errors(&self) -> Vec<(Field, &'static str)> {
        let mut errors = Vec::new();
        let at_least = |text: &str, min: u64| text.parse::<u64>().is_ok_and(|n| n >= min);
        for (field, min) in [
            (Field::Name, None),
            (Field::Cores, Some(1)),
            (Field::Memory, Some(16)),
        ] {
            let text = self.out(field);
            if !self.changed(field) {
                continue;
            }
            if text.is_empty() {
                // The config has it (else empty is unchanged): emptying
                // would delete it.
                errors.push((field, REQUIRED));
            } else if let Some(min) = min
                && !at_least(text, min)
            {
                let why = if field == Field::Cores {
                    CORES_INVALID
                } else {
                    MEMORY_INVALID
                };
                errors.push((field, why));
            }
        }
        errors
    }

    /// The raw rows whose changed value is refused: an emptied one.
    pub fn raw_errors(&self) -> Vec<(&str, &'static str)> {
        self.changed_raw()
            .filter(|r| r.value.trim().is_empty())
            .map(|r| (r.key.as_str(), RAW_EMPTY))
            .collect()
    }

    /// After a digest conflict: the form over `fresh`, with the user's
    /// changes (against the old config) put back on top and the rows they
    /// removed still removed.
    pub fn rebase(&self, fresh: &GuestConfig, pending: &[PendingEntry]) -> ConfigForm {
        let mut form = ConfigForm::from(self.kind, fresh, pending);
        for field in Field::ALL.into_iter().filter(|&f| self.changed(f)) {
            form.set_value(field, self.value(field));
        }
        for row in self.changed_raw() {
            match form.raw.iter_mut().find(|r| r.key == row.key) {
                Some(theirs) if theirs.editable => theirs.value.clone_from(&row.value),
                Some(_) => {}
                None => form.raw.push(row.clone()),
            }
        }
        for key in self.removed_raw() {
            form.raw.retain(|r| r.key != key || !r.editable);
        }
        form
    }
}

/// A value waiting for a restart, as the copy table words it.
pub fn pending_text(current: &str, pending: &str) -> String {
    format!("{current} → {pending} (applies on reboot)")
}

/// The named field config key `key` is for, on a guest of `kind`.
fn field_of(kind: GuestKind, key: &str) -> Option<Field> {
    Field::ALL.into_iter().find(|f| f.key(kind) == key)
}

/// `4096 MiB (4 GiB)` for a memory field holding `4096`; `None` unless it
/// holds a whole number.
pub fn memory_text(mib: &str) -> Option<String> {
    let mib: u64 = mib.trim().parse().ok()?;
    let gib = format!("{:.2}", mib as f64 / 1024.0);
    let gib = gib.trim_end_matches('0').trim_end_matches('.');
    Some(format!("{mib} MiB ({gib} GiB)"))
}

/// Ruling D: Proxmox's text for a config that changed since it was read
/// (`detected modified configuration - file changed by other user? Try
/// again.`), either phrase, any case.
pub fn is_digest_conflict(reason: &str) -> bool {
    let reason = reason.to_lowercase();
    [
        "detected modified configuration",
        "file changed by other user",
    ]
    .iter()
    .any(|needle| reason.contains(needle))
}

/// A failed save was refused for a stale digest: an HTTP 500 with
/// [`is_digest_conflict`]'s text, or a 400 that refuses the `digest`
/// parameter.
pub fn conflict_error(e: &ApiError) -> bool {
    match e {
        ApiError::Http {
            status: 500,
            reason,
            ..
        } => is_digest_conflict(reason),
        ApiError::Invalid { reason, fields, .. } => {
            is_digest_conflict(reason) || fields.contains_key("digest")
        }
        _ => false,
    }
}

/// How a line break shows in the one-line description field.
const LINE_BREAK: char = '⏎';

/// The description as its one-line field shows it.
fn description_shown(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\n', &LINE_BREAK.to_string())
}

/// The description from its one-line field.
fn description_from(shown: &str) -> String {
    shown.replace(LINE_BREAK, "\n")
}

/// What the section says above the form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// The copy table's conflict text.
    Conflict,
    /// The save failed: why.
    Failed(String),
}

impl Notice {
    pub fn text(&self) -> &str {
        match self {
            Notice::Conflict => CONFLICT_TEXT,
            Notice::Failed(why) => why,
        }
    }
}

/// The fields with a text input, in [`Field`] order.
const TEXT_FIELDS: [Field; 4] = [Field::Name, Field::Cores, Field::Memory, Field::Description];

/// An overview's Config section.
pub struct ConfigSection {
    data: Entity<DetailData>,
    servers: Entity<Servers>,
    /// `None` until the config first loads.
    form: Option<ConfigForm>,
    /// A save went through: the next config load after the write is
    /// rebased with only the edits made since (see `sent`).
    applied: bool,
    /// The form as the save in flight (or just applied) sent it.
    sent: Option<ConfigForm>,
    /// When the config shown was fetched: a later fetch is a new load.
    seen_config: Option<std::time::SystemTime>,
    /// The save call in flight.
    saving: Option<Task<()>>,
    /// The QEMU task a save became, until it ends.
    task: Option<Upid>,
    notice: Option<Notice>,
    /// The server's per-key refusals (`ApiError::Invalid`), until that key
    /// changes or the next save.
    field_errors: BTreeMap<String, String>,
    /// Why the new raw row can't be added.
    add_error: Option<&'static str>,
    inputs: [Entity<TextInput>; 4],
    raw_inputs: Vec<(String, Entity<TextInput>, Subscription)>,
    new_key: Entity<TextInput>,
    new_value: Entity<TextInput>,
    /// The form changed under the inputs: set their text on the next draw.
    sync_inputs: bool,
    /// A row was added: empty the new-row inputs on the next draw.
    clear_new_row: bool,
    focus_handle: FocusHandle,
    _subs: Vec<Subscription>,
}

impl ConfigSection {
    pub fn new(servers: Entity<Servers>, data: Entity<DetailData>, cx: &mut Context<Self>) -> Self {
        let theme = TerminalTheme::from_theme(cx.theme());
        let input = |placeholder: &str, cx: &mut Context<Self>| {
            let placeholder = placeholder.to_owned();
            cx.new(|cx| TextInput::new(placeholder, theme.foreground, theme.cursor, cx))
        };
        let inputs = [
            input("", cx),
            input("", cx),
            input("MiB", cx),
            input("", cx),
        ];
        let new_key = input("key", cx);
        let new_value = input("value", cx);
        let mut subs = vec![
            cx.observe(&data, |this, _, cx| this.on_data(cx)),
            cx.observe(&servers, |_, _, cx| cx.notify()),
            cx.subscribe(&servers, |this, _, event, cx| this.on_servers(event, cx)),
        ];
        for (field, input) in TEXT_FIELDS.into_iter().zip(&inputs) {
            subs.push(cx.observe(input, move |this, input, cx| {
                let text = input.read(cx).text().to_owned();
                this.on_field_text(field, &text, cx);
            }));
        }
        subs.push(cx.observe(&new_key, |this, _, cx| {
            if this.add_error.take().is_some() {
                cx.notify();
            }
        }));
        let mut section = ConfigSection {
            data,
            servers,
            form: None,
            applied: false,
            sent: None,
            seen_config: None,
            saving: None,
            task: None,
            notice: None,
            field_errors: BTreeMap::new(),
            add_error: None,
            inputs,
            raw_inputs: Vec::new(),
            new_key,
            new_value,
            sync_inputs: true,
            clear_new_row: false,
            focus_handle: cx.focus_handle(),
            _subs: subs,
        };
        section.on_data(cx);
        section
    }

    pub fn form(&self) -> Option<&ConfigForm> {
        self.form.as_ref()
    }

    pub fn notice(&self) -> Option<&Notice> {
        self.notice.as_ref()
    }

    /// What shows under `field`: its local refusal, else the server's.
    pub fn field_message(&self, field: Field) -> Option<String> {
        let form = self.form.as_ref()?;
        form.errors()
            .into_iter()
            .find(|(f, _)| *f == field)
            .map(|(_, why)| why.to_owned())
            .or_else(|| self.field_errors.get(field.key(form.kind)).cloned())
    }

    /// What shows under raw row `key`: its local refusal, else the
    /// server's.
    pub fn raw_message(&self, key: &str) -> Option<&str> {
        self.form
            .as_ref()
            .and_then(|f| f.raw_errors().into_iter().find(|(k, _)| *k == key))
            .map(|(_, why)| why)
            .or_else(|| self.field_errors.get(key).map(String::as_str))
    }

    /// Changes the form (the inputs follow on the next draw).
    pub fn edit_form(&mut self, edit: impl FnOnce(&mut ConfigForm), cx: &mut Context<Self>) {
        if let Some(form) = &mut self.form {
            edit(form);
            self.sync_inputs = true;
            cx.notify();
        }
    }

    /// The guest has an action (this save, its task, a power action) in
    /// flight.
    fn busy(&self, cx: &App) -> bool {
        let data = self.data.read(cx);
        self.servers
            .read(cx)
            .state(&data.server)
            .is_some_and(|s| s.pending.contains(&data.vmid))
    }

    /// What Save would send, or why it is off (`None`: nothing to say,
    /// e.g. nothing changed, or the fields say why themselves).
    fn sendable(&self, cx: &App) -> Result<ConfigEdit, Option<&'static str>> {
        let form = self.form.as_ref().ok_or(None)?;
        let edit = form.edit().ok_or(None)?;
        if self.saving.is_some() || self.busy(cx) {
            return Err(Some(BUSY_TEXT));
        }
        if !form.errors().is_empty() || !form.raw_errors().is_empty() {
            return Err(None);
        }
        if edit.digest.is_empty() {
            return Err(Some(NO_DIGEST_TEXT));
        }
        Ok(edit)
    }

    /// Saves the edits, if Save is on.
    pub fn save(&mut self, cx: &mut Context<Self>) {
        let Ok(edit) = self.sendable(cx) else {
            return;
        };
        let (server, vmid) = {
            let data = self.data.read(cx);
            (data.server.clone(), data.vmid)
        };
        let sent = self
            .servers
            .update(cx, |s, cx| s.save_config(&server, vmid, edit, cx));
        match sent {
            Err(why) => self.notice = Some(Notice::Failed(why)),
            Ok(answer) => {
                self.notice = None;
                self.field_errors.clear();
                self.sent = self.form.clone();
                self.saving = Some(cx.spawn(async move |this, cx| {
                    let result = answer.await;
                    let _ = this.update(cx, |this, cx| this.on_saved(result, cx));
                }));
            }
        }
        cx.notify();
    }

    fn on_saved(&mut self, result: Result<ConfigApplied, ApiError>, cx: &mut Context<Self>) {
        self.saving = None;
        match result {
            Ok(ConfigApplied::Task(upid)) => {
                self.applied = true;
                self.task = Some(upid.clone());
                self.data.update(cx, |d, cx| {
                    d.reload_when_done(upid, &[DetailKind::Config], cx)
                });
            }
            Ok(ConfigApplied::Done) => {
                self.applied = true;
                self.data.update(cx, |d, cx| d.want(DetailKind::Config, cx));
            }
            Err(e) if conflict_error(&e) => {
                // The edits stay; the fresh config is rebased under them
                // when it arrives.
                self.sent = None;
                self.notice = Some(Notice::Conflict);
                self.data.update(cx, |d, cx| d.want(DetailKind::Config, cx));
            }
            Err(ApiError::Invalid { reason, fields, .. }) => {
                self.sent = None;
                self.notice = Some(Notice::Failed(reason));
                self.field_errors = fields;
            }
            Err(e) => {
                self.sent = None;
                self.notice = Some(Notice::Failed(e.message()));
            }
        }
        cx.notify();
    }

    fn on_servers(&mut self, event: &ServersEvent, cx: &mut Context<Self>) {
        let ServersEvent::TaskFinished { upid, outcome, .. } = event else {
            return;
        };
        if self.task.as_ref() != Some(upid) {
            return;
        }
        self.task = None;
        match outcome {
            TaskOutcome::Ok | TaskOutcome::Warnings(_) | TaskOutcome::Running => {}
            // Not applied (or not known to be): the edits stay, rebased
            // onto whatever the reload brings.
            TaskOutcome::Failed(why) => {
                self.applied = false;
                self.sent = None;
                self.notice = Some(Notice::Failed(why.clone()));
            }
            TaskOutcome::Unknown => {
                self.applied = false;
                self.sent = None;
            }
        }
        cx.notify();
    }

    /// The tab's data changed. A new config load rebuilds the form over
    /// it, keeping the user's edits:
    /// - after an applied save, only those made since it was sent;
    /// - otherwise all of them; if the config changed on the server under
    ///   unsaved edits, the conflict copy says so (nothing is forced: Save
    ///   is still the user's).
    fn on_data(&mut self, cx: &mut Context<Self>) {
        let data = self.data.read(cx);
        let Some(config) = data.config.as_ref() else {
            return;
        };
        let fetched = data.fetched_at[DetailKind::Config.index()];
        if self.form.is_some() && fetched == self.seen_config {
            return;
        }
        let sent = self.sent.as_ref().filter(|_| self.applied);
        if let Some(sent) = sent
            && config.digest == sent.base().digest
            && self.form.as_ref().is_some_and(|f| f.kind == data.kind)
        {
            // Read before the save wrote: wait for the load after it.
            self.seen_config = fetched;
            return;
        }
        self.seen_config = fetched;
        let same = self.form.as_ref().is_some_and(|f| {
            f.base() == config && f.pending() == &data.pending[..] && f.kind == data.kind
        });
        let (form, conflict) = match (&self.form, sent) {
            _ if same => (None, false),
            (Some(form), Some(sent)) if form.kind == data.kind => {
                (Some(form.rebase_since(sent, config, &data.pending)), false)
            }
            (Some(form), None) if form.kind == data.kind => {
                let conflict = form.edit().is_some() && form.base().digest != config.digest;
                (Some(form.rebase(config, &data.pending)), conflict)
            }
            _ => (
                Some(ConfigForm::from(data.kind, config, &data.pending)),
                false,
            ),
        };
        if self.applied {
            self.applied = false;
            self.sent = None;
            self.field_errors.clear();
            if self.notice != Some(Notice::Conflict) {
                self.notice = None;
            }
        }
        if conflict {
            self.notice = Some(Notice::Conflict);
        }
        if let Some(form) = form {
            self.form = Some(form);
            self.sync_inputs = true;
        }
        cx.notify();
    }

    fn on_field_text(&mut self, field: Field, text: &str, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else {
            return;
        };
        let text = match field {
            Field::Description => description_from(text),
            _ => text.to_owned(),
        };
        if form.value(field) != text {
            form.set_value(field, &text);
            self.field_errors.remove(field.key(form.kind));
            cx.notify();
        }
    }

    fn on_raw_text(&mut self, key: &str, text: &str, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else {
            return;
        };
        if form.raw.iter().any(|r| r.key == key && r.value != text) {
            form.set_raw(key, text);
            self.field_errors.remove(key);
            cx.notify();
        }
    }

    /// Esc: drops every edit. Not while a field is composing (the input
    /// method has Esc).
    fn discard(&mut self, _: &DiscardConfig, _: &mut Window, cx: &mut Context<Self>) {
        let composing = self
            .inputs
            .iter()
            .chain(self.raw_inputs.iter().map(|(_, i, _)| i))
            .chain([&self.new_key, &self.new_value])
            .any(|i| i.read(cx).composing());
        if composing {
            cx.propagate();
            return;
        }
        if let Some(form) = &self.form {
            self.form = Some(ConfigForm::from(form.kind, form.base(), form.pending()));
        }
        self.field_errors.clear();
        self.add_error = None;
        if matches!(self.notice, Some(Notice::Conflict)) {
            self.notice = None;
        }
        self.sync_inputs = true;
        cx.notify();
    }

    fn add_row(&mut self, cx: &mut Context<Self>) {
        let key = self.new_key.read(cx).text().to_owned();
        let value = self.new_value.read(cx).text().to_owned();
        let Some(form) = &mut self.form else {
            return;
        };
        match form.add_raw(&key, &value) {
            Ok(()) => {
                self.add_error = None;
                self.clear_new_row = true;
                self.sync_inputs = true;
            }
            Err(why) => self.add_error = Some(why),
        }
        cx.notify();
    }

    /// Sets the inputs' text from the form, and makes one input per
    /// editable raw row.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_inputs = false;
        let Some(form) = self.form.clone() else {
            return;
        };
        for (field, input) in TEXT_FIELDS.into_iter().zip(self.inputs.clone()) {
            let shown = match field {
                Field::Description => description_shown(form.value(field)),
                _ => form.value(field).to_owned(),
            };
            set_text(&input, &shown, window, cx);
        }
        let mut old = std::mem::take(&mut self.raw_inputs);
        for row in form.raw.iter().filter(|r| r.editable) {
            let entry = match old.iter().position(|(k, _, _)| *k == row.key) {
                Some(i) => old.swap_remove(i),
                None => {
                    let theme = TerminalTheme::from_theme(cx.theme());
                    let (fg, cursor) = (theme.foreground, theme.cursor);
                    let input = cx.new(|cx| TextInput::new("", fg, cursor, cx));
                    let key = row.key.clone();
                    let sub = cx.observe(&input, move |this, input, cx| {
                        let text = input.read(cx).text().to_owned();
                        this.on_raw_text(&key, &text, cx);
                    });
                    (row.key.clone(), input, sub)
                }
            };
            set_text(&entry.1, &row.value, window, cx);
            self.raw_inputs.push(entry);
        }
        if std::mem::take(&mut self.clear_new_row) {
            set_text(&self.new_key.clone(), "", window, cx);
            set_text(&self.new_value.clone(), "", window, cx);
        }
    }

    fn raw_input(&self, key: &str) -> Option<&Entity<TextInput>> {
        self.raw_inputs
            .iter()
            .find(|(k, _, _)| k == key)
            .map(|(_, i, _)| i)
    }

    fn boxed(&self, input: &Entity<TextInput>, cx: &App) -> gpui::Div {
        let theme = TerminalTheme::from_theme(cx.theme());
        div()
            .flex_1()
            .min_w(px(120.))
            .px(px(8.))
            .py(px(4.))
            .rounded(px(5.))
            .border_1()
            .border_color(theme.selection)
            .bg(theme.ansi[0].opacity(0.5))
            .child(input.clone())
    }

    fn error_line(&self, text: impl Into<String>, cx: &App) -> AnyElement {
        let theme = TerminalTheme::from_theme(cx.theme());
        div()
            .text_size(px(12.))
            .text_color(theme.ansi[1])
            .child(text.into())
            .into_any_element()
    }

    /// Key `key`'s pending change, as a line under its row.
    fn pending_line(&self, form: &ConfigForm, key: &str, cx: &App) -> Option<AnyElement> {
        let theme = TerminalTheme::from_theme(cx.theme());
        let entry = form.pending().iter().find(|p| p.key == key)?;
        let muted = theme.ansi[8];
        let current = entry.value.clone().unwrap_or_else(|| "—".to_owned());
        if entry.delete {
            return Some(
                div()
                    .flex()
                    .gap(px(4.))
                    .text_size(px(12.))
                    .text_color(theme.ansi[3])
                    .child(div().line_through().child(current))
                    .child(div().text_color(muted).child("(applies on reboot)"))
                    .into_any_element(),
            );
        }
        let pending = entry
            .pending
            .as_ref()
            .filter(|p| Some(*p) != entry.value.as_ref())?;
        Some(
            div()
                .text_size(px(12.))
                .text_color(theme.ansi[3])
                .child(pending_text(&current, pending))
                .into_any_element(),
        )
    }

    fn field_row(&self, form: &ConfigForm, field: Field, cx: &mut Context<Self>) -> AnyElement {
        let theme = TerminalTheme::from_theme(cx.theme());
        let muted = theme.ansi[8];
        let control =
            match field {
                Field::OnBoot => {
                    let on = form.onboot();
                    div()
                        .id("config-onboot")
                        .flex()
                        .gap(px(6.))
                        .cursor_pointer()
                        .child(if on { "☑" } else { "☐" })
                        .child(div().text_color(muted).child(if on { "Yes" } else { "No" }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.edit_form(|f| f.set_onboot(!on), cx)
                        }))
                        .into_any_element()
                }
                field => {
                    let index = TEXT_FIELDS.iter().position(|f| *f == field).unwrap_or(0);
                    let mut row = div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(self.boxed(&self.inputs[index], cx));
                    if field == Field::Memory {
                        row = row.children(
                            memory_text(form.value(Field::Memory))
                                .map(|t| div().text_color(muted).child(t)),
                        );
                    }
                    row.into_any_element()
                }
            };
        let key = field.key(form.kind);
        div()
            .flex()
            .gap(px(12.))
            .child(
                div()
                    .w(px(110.))
                    .pt(px(4.))
                    .text_color(muted)
                    .child(field.label(form.kind)),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(control)
                    .children(self.pending_line(form, key, cx))
                    .children(self.field_message(field).map(|m| self.error_line(m, cx))),
            )
            .into_any_element()
    }

    fn raw_row(
        &self,
        form: &ConfigForm,
        index: usize,
        row: &RawRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = TerminalTheme::from_theme(cx.theme());
        let muted = theme.ansi[8];
        let value = match self.raw_input(&row.key).filter(|_| row.editable) {
            Some(input) => {
                let key = row.key.clone();
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(self.boxed(input, cx))
                    .child(
                        div()
                            .id(("config-remove", index))
                            .text_color(muted)
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme.ansi[1]))
                            .child("Remove")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let key = key.clone();
                                this.edit_form(|f| f.remove_raw(&key), cx)
                            })),
                    )
                    .into_any_element()
            }
            None => div()
                .pt(px(4.))
                .text_color(muted)
                .child(row.value.clone())
                .into_any_element(),
        };
        div()
            .flex()
            .gap(px(12.))
            .child(
                div()
                    .w(px(110.))
                    .pt(px(4.))
                    .text_color(muted)
                    .child(row.key.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(value)
                    .children(self.pending_line(form, &row.key, cx))
                    .children(self.raw_message(&row.key).map(|m| self.error_line(m, cx))),
            )
            .into_any_element()
    }

    fn button(
        &self,
        id: &'static str,
        text: &'static str,
        enabled: bool,
        cx: &App,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = TerminalTheme::from_theme(cx.theme());
        div()
            .id(id)
            .px(px(12.))
            .py(px(4.))
            .rounded(px(5.))
            .border_1()
            .border_color(theme.selection)
            .when(enabled, |d| {
                d.cursor_pointer().bg(theme.selection.opacity(0.6))
            })
            .when(!enabled, |d| d.text_color(theme.ansi[8]).opacity(0.6))
            .child(text)
    }
}

/// Sets `input`'s text unless it already holds it (the cursor stays).
fn set_text(input: &Entity<TextInput>, text: &str, window: &mut Window, cx: &mut App) {
    input.update(cx, |input, cx| {
        if input.text() != text {
            input.set_text(text, window, cx);
        }
    });
}

impl Focusable for ConfigSection {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ConfigSection {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.sync_inputs {
            self.sync(window, cx);
        }
        let theme = TerminalTheme::from_theme(cx.theme());
        let muted = theme.ansi[8];
        let root = div()
            .id("guest-config")
            .key_context(GUEST_CONFIG_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::discard))
            .on_action(cx.listener(|this, _: &SaveConfig, _, cx| this.save(cx)))
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(10.));
        let Some(form) = self.form.clone() else {
            let data = self.data.read(cx);
            let text = data
                .error(DetailKind::Config)
                .map_or_else(|| "Loading the config…".to_owned(), str::to_owned);
            return root.child(div().text_color(muted).child(text));
        };
        let sendable = self.sendable(cx);
        let hint = match &sendable {
            Ok(_) => Some("⌘S saves, Esc discards."),
            Err(why) => *why,
        };
        let shown: Vec<&str> = Field::ALL
            .iter()
            .map(|f| f.key(form.kind))
            .chain(form.raw.iter().map(|r| r.key.as_str()))
            .collect();
        let orphans: Vec<PendingEntry> = form
            .pending()
            .iter()
            .filter(|p| !shown.contains(&p.key.as_str()))
            .cloned()
            .collect();
        let fields: Vec<AnyElement> = Field::ALL
            .into_iter()
            .map(|f| self.field_row(&form, f, cx))
            .collect();
        let raws: Vec<AnyElement> = form
            .raw
            .iter()
            .enumerate()
            .map(|(i, r)| self.raw_row(&form, i, r, cx))
            .collect();
        let orphan_rows: Vec<AnyElement> = orphans
            .iter()
            .map(|p| {
                div()
                    .flex()
                    .gap(px(12.))
                    .child(div().w(px(110.)).text_color(muted).child(p.key.clone()))
                    .children(self.pending_line(&form, &p.key, cx))
                    .into_any_element()
            })
            .collect();
        // The server's refusals of keys no row shows.
        let stray: Vec<String> = self
            .field_errors
            .iter()
            .filter(|(k, _)| !shown.contains(&k.as_str()))
            .map(|(k, why)| format!("{k}: {why}"))
            .collect();
        let can_save = sendable.is_ok();
        let changed = form.edit().is_some();
        root.children(self.notice.as_ref().map(|n| {
            let color = match n {
                Notice::Conflict => theme.ansi[3],
                Notice::Failed(_) => theme.ansi[1],
            };
            div().text_color(color).child(n.text().to_owned())
        }))
        .children(stray.into_iter().map(|line| self.error_line(line, cx)))
        .children(fields)
        .child(
            div()
                .pt(px(6.))
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(muted)
                .child("All keys"),
        )
        .children(raws)
        .children(orphan_rows)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(div().w(px(110.)).child(self.boxed(&self.new_key, cx)))
                .child(self.boxed(&self.new_value, cx))
                .child(
                    self.button("config-add", "Add", true, cx)
                        .on_click(cx.listener(|this, _, _, cx| this.add_row(cx))),
                ),
        )
        .children(self.add_error.map(|e| self.error_line(e, cx)))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .pt(px(6.))
                .child(
                    self.button("config-save", "Save", can_save, cx)
                        .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                )
                .child(
                    self.button("config-discard", "Discard", changed, cx)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.discard(&DiscardConfig, window, cx)
                        })),
                )
                .children(hint.map(|h| div().text_size(px(12.)).text_color(muted).child(h))),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn config(digest: &str, entries: &[(&str, &str)]) -> GuestConfig {
        GuestConfig {
            digest: digest.into(),
            entries: entries
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        }
    }

    fn qemu() -> GuestConfig {
        config(
            "d1",
            &[
                ("boot", "order=scsi0;net0"),
                ("cores", "2"),
                ("memory", "4096"),
                ("name", "web01"),
                ("net0", "virtio=BC:24:11:AA:BB:CC,bridge=vmbr0"),
                ("onboot", "1"),
                ("description", "line one\nline two"),
                ("scsi0", "local-lvm:vm-101-disk-0,size=32G"),
                ("efidisk0", "local-lvm:vm-101-disk-1,size=4M"),
                ("unused0", "local-lvm:vm-101-disk-2"),
                ("ostype", "l26"),
            ],
        )
    }

    fn raw_keys(form: &ConfigForm) -> Vec<(&str, bool)> {
        form.raw
            .iter()
            .map(|r| (r.key.as_str(), r.editable))
            .collect()
    }

    #[test]
    fn read_only_keys() {
        for key in [
            "scsi0",
            "virtio12",
            "sata3",
            "ide2",
            "mp0",
            "unused1",
            "net0",
            "efidisk0",
            "tpmstate0",
            "rootfs",
            "digest",
        ] {
            assert!(read_only_key(key), "{key}");
        }
        for key in [
            "scsi", "net", "netx0", "boot", "ostype", "scsihw", "mp0a", "agent",
        ] {
            assert!(!read_only_key(key), "{key}");
        }
    }

    #[test]
    fn form_maps_fields() {
        let form = ConfigForm::from(GuestKind::Qemu, &qemu(), &[]);
        assert_eq!(form.value(Field::Name), "web01");
        assert_eq!(form.value(Field::Cores), "2");
        assert_eq!(form.value(Field::Memory), "4096");
        assert!(form.onboot());
        assert_eq!(form.value(Field::Description), "line one\nline two");
        assert_eq!(
            raw_keys(&form),
            vec![
                ("boot", true),
                ("net0", false),
                ("scsi0", false),
                ("efidisk0", false),
                ("unused0", false),
                ("ostype", true),
            ]
        );
        assert_eq!(form.edit(), None);

        let ct = config(
            "d2",
            &[
                ("hostname", "ct200"),
                ("memory", "1024"),
                ("rootfs", "local-lvm:vm-200-disk-0,size=8G"),
                ("mp0", "local-lvm:vm-200-disk-1,mp=/data"),
                ("net0", "name=eth0,bridge=vmbr0"),
                ("swap", "512"),
            ],
        );
        let form = ConfigForm::from(GuestKind::Lxc, &ct, &[]);
        assert_eq!(Field::Name.label(GuestKind::Lxc), "Hostname");
        assert_eq!(form.value(Field::Name), "ct200");
        assert_eq!(form.value(Field::Cores), "");
        assert!(!form.onboot());
        assert_eq!(
            raw_keys(&form),
            vec![
                ("rootfs", false),
                ("mp0", false),
                ("net0", false),
                ("swap", true)
            ]
        );
        // A QEMU-only key on a container is just a raw row.
        let odd = config("d3", &[("name", "x")]);
        let form = ConfigForm::from(GuestKind::Lxc, &odd, &[]);
        assert_eq!(raw_keys(&form), vec![("name", true)]);
    }

    #[test]
    fn edit_only_changes() {
        let mut form = ConfigForm::from(GuestKind::Qemu, &qemu(), &[]);
        form.set_value(Field::Cores, "4");
        form.set_value(Field::Name, "web01");
        form.set_raw("ostype", "win11");
        // Read-only rows can't change.
        form.set_raw("net0", "e1000=AA:BB:CC:DD:EE:FF");
        assert_eq!(
            form.edit(),
            Some(ConfigEdit {
                digest: "d1".into(),
                set: vec![
                    ("cores".into(), "4".into()),
                    ("ostype".into(), "win11".into())
                ],
                delete: vec![],
            })
        );
        // Back as it was: nothing.
        form.set_value(Field::Cores, "2");
        form.set_raw("ostype", "l26");
        assert_eq!(form.edit(), None);
        // Onboot off is sent as 0; a cleared description deletes it.
        form.set_onboot(false);
        form.set_value(Field::Description, "");
        assert_eq!(
            form.edit(),
            Some(ConfigEdit {
                digest: "d1".into(),
                set: vec![("onboot".into(), "0".into())],
                delete: vec!["description".into()],
            })
        );
        // A key the config lacks: off unchanged sends nothing, on sends 1.
        let mut form = ConfigForm::from(GuestKind::Lxc, &config("d", &[]), &[]);
        form.set_onboot(false);
        assert_eq!(form.edit(), None);
        form.set_onboot(true);
        form.set_value(Field::Description, "a\nb");
        let edit = form.edit().unwrap();
        assert_eq!(
            edit.set,
            vec![
                ("onboot".into(), "1".into()),
                ("description".into(), "a\nb".into())
            ]
        );
    }

    #[test]
    fn removed_raw_row_deletes() {
        let mut form = ConfigForm::from(GuestKind::Qemu, &qemu(), &[]);
        form.remove_raw("ostype");
        // Read-only rows stay.
        form.remove_raw("scsi0");
        assert!(form.raw.iter().any(|r| r.key == "scsi0"));
        assert_eq!(form.add_raw("agent", "1"), Ok(()));
        assert_eq!(
            form.edit(),
            Some(ConfigEdit {
                digest: "d1".into(),
                set: vec![("agent".into(), "1".into())],
                delete: vec!["ostype".into()],
            })
        );
        // Removing an added row leaves nothing to send for it.
        form.remove_raw("agent");
        assert_eq!(form.edit().unwrap().set, vec![]);
        // What can't be added.
        assert!(form.add_raw("", "1").is_err());
        assert!(form.add_raw("boot", "x").is_err(), "already there");
        assert!(form.add_raw("net1", "x").is_err(), "read-only");
        assert!(form.add_raw("cores", "4").is_err(), "a named field");
        assert!(form.add_raw("Bad Key", "x").is_err());
        // A removed key can be added back (as a change of value).
        assert_eq!(form.add_raw("ostype", "win11"), Ok(()));
        let edit = form.edit().unwrap();
        assert_eq!(edit.set, vec![("ostype".into(), "win11".into())]);
        assert_eq!(edit.delete, Vec::<String>::new());
    }

    #[test]
    fn local_validation() {
        let mut form = ConfigForm::from(GuestKind::Qemu, &qemu(), &[]);
        assert_eq!(form.errors(), vec![]);
        form.set_value(Field::Cores, "0");
        form.set_value(Field::Memory, "8");
        assert_eq!(
            form.errors(),
            vec![
                (Field::Cores, CORES_INVALID),
                (Field::Memory, MEMORY_INVALID)
            ]
        );
        form.set_value(Field::Cores, "two");
        form.set_value(Field::Memory, "16");
        assert_eq!(form.errors(), vec![(Field::Cores, CORES_INVALID)]);
        form.set_value(Field::Cores, " 4 ");
        assert_eq!(form.errors(), vec![]);
        // Cleared: refused (only Remove or the description deletes), and
        // nothing would be deleted.
        form.set_value(Field::Cores, "");
        form.set_value(Field::Memory, " ");
        form.set_value(Field::Name, "");
        assert_eq!(
            form.errors(),
            vec![
                (Field::Name, REQUIRED),
                (Field::Cores, REQUIRED),
                (Field::Memory, REQUIRED)
            ]
        );
        assert_eq!(form.edit(), None);
        // A field the config lacks may stay empty.
        let bare = ConfigForm::from(GuestKind::Lxc, &config("d", &[]), &[]);
        assert_eq!(bare.errors(), vec![]);
        // An unchanged odd value from the server is never refused.
        let odd = config("d", &[("memory", "current=4096")]);
        let form = ConfigForm::from(GuestKind::Qemu, &odd, &[]);
        assert_eq!(form.errors(), vec![]);
    }

    /// Review Focus #3: the user changed cores while the server changed
    /// memory (and so the digest): both survive, with the new digest.
    #[test]
    fn rebase_keeps_user_values() {
        let mut form = ConfigForm::from(GuestKind::Qemu, &qemu(), &[]);
        form.set_value(Field::Cores, "4");
        form.remove_raw("ostype");
        form.add_raw("agent", "1").unwrap();
        let mut fresh = qemu();
        fresh.digest = "d2".into();
        for (k, v) in &mut fresh.entries {
            if k == "memory" {
                *v = "8192".into();
            }
        }
        fresh.entries.push(("tags".into(), "prod".into()));
        let pending = vec![PendingEntry {
            key: "memory".into(),
            value: Some("8192".into()),
            pending: Some("16384".into()),
            delete: false,
        }];
        let rebased = form.rebase(&fresh, &pending);
        assert_eq!(rebased.value(Field::Cores), "4");
        assert_eq!(rebased.value(Field::Memory), "8192");
        assert_eq!(rebased.base().digest, "d2");
        assert_eq!(rebased.pending(), &pending[..]);
        assert!(rebased.raw.iter().any(|r| r.key == "tags"));
        assert!(!rebased.raw.iter().any(|r| r.key == "ostype"));
        assert_eq!(
            rebased.edit(),
            Some(ConfigEdit {
                digest: "d2".into(),
                set: vec![("cores".into(), "4".into()), ("agent".into(), "1".into())],
                delete: vec!["ostype".into()],
            })
        );
        // Nothing changed by the user: just the fresh config.
        let plain = ConfigForm::from(GuestKind::Qemu, &qemu(), &[]).rebase(&fresh, &[]);
        assert_eq!(plain, ConfigForm::from(GuestKind::Qemu, &fresh, &[]));
        // A row the user removed that the server removed too: gone, no delete.
        fresh.entries.retain(|(k, _)| k != "ostype");
        let rebased = form.rebase(&fresh, &[]);
        assert_eq!(rebased.edit().unwrap().delete, Vec::<String>::new());
    }

    #[test]
    fn pending_text_exact() {
        assert_eq!(
            pending_text("2048", "4096"),
            "2048 → 4096 (applies on reboot)"
        );
        assert_eq!(memory_text("4096").as_deref(), Some("4096 MiB (4 GiB)"));
        assert_eq!(memory_text("1536").as_deref(), Some("1536 MiB (1.5 GiB)"));
        assert_eq!(memory_text("1000").as_deref(), Some("1000 MiB (0.98 GiB)"));
        assert_eq!(memory_text(" 512 ").as_deref(), Some("512 MiB (0.5 GiB)"));
        assert_eq!(memory_text("lots"), None);
        assert_eq!(memory_text(""), None);
    }

    /// Emptying a raw row's value is refused; only Remove deletes.
    #[test]
    fn emptied_raw_row_is_refused() {
        let mut form = ConfigForm::from(GuestKind::Qemu, &qemu(), &[]);
        form.set_raw("ostype", "");
        assert_eq!(form.raw_errors(), vec![("ostype", RAW_EMPTY)]);
        assert_eq!(form.edit(), None, "no delete for an emptied row");
        form.set_raw("ostype", "  ");
        assert_eq!(form.raw_errors(), vec![("ostype", RAW_EMPTY)]);
        form.set_raw("ostype", "l26");
        assert_eq!(form.raw_errors(), vec![]);
        // An added row emptied later: refused too, nothing sent for it.
        form.add_raw("agent", "1").unwrap();
        form.set_raw("agent", "");
        assert_eq!(form.raw_errors(), vec![("agent", RAW_EMPTY)]);
        assert_eq!(form.edit(), None);
        // A new row needs a value.
        assert_eq!(form.add_raw("tags", ""), Err("Enter a value."));
        assert_eq!(form.add_raw("tags", " "), Err("Enter a value."));
    }

    /// The description's one-line round trip (CRLF, a literal ⏎) leaves
    /// an untouched form clean.
    #[test]
    fn description_round_trip_is_clean() {
        for text in ["a\r\nb", "a\nb⏎c", "plain", ""] {
            let cfg = config("d", &[("description", text)]);
            let mut form = ConfigForm::from(GuestKind::Qemu, &cfg, &[]);
            let back = description_from(&description_shown(form.value(Field::Description)));
            form.set_value(Field::Description, &back);
            assert!(!form.changed(Field::Description), "{text:?}");
            assert_eq!(form.edit(), None, "{text:?}");
            form.set_value(Field::Description, "new");
            assert!(form.changed(Field::Description));
        }
    }

    /// After an applied save: only what changed since it was sent goes
    /// back on top of the fresh config.
    #[test]
    fn rebase_since_keeps_only_later_edits() {
        let mut sent = ConfigForm::from(GuestKind::Qemu, &qemu(), &[]);
        sent.set_value(Field::Memory, "8192");
        sent.remove_raw("ostype");
        let mut now = sent.clone();
        now.set_value(Field::Cores, "6");
        // The write: memory went to pending, the rest applied.
        let mut fresh = qemu();
        fresh.digest = "d2".into();
        fresh.entries.retain(|(k, _)| k != "ostype");
        let pending = vec![PendingEntry {
            key: "memory".into(),
            value: Some("4096".into()),
            pending: Some("8192".into()),
            delete: false,
        }];
        let form = now.rebase_since(&sent, &fresh, &pending);
        assert_eq!(form.value(Field::Cores), "6");
        assert_eq!(
            form.value(Field::Memory),
            "4096",
            "the pending value isn't an edit"
        );
        assert_eq!(form.base().digest, "d2");
        assert_eq!(
            form.edit(),
            Some(ConfigEdit {
                digest: "d2".into(),
                set: vec![("cores".into(), "6".into())],
                delete: vec![],
            })
        );
        // Nothing since: clean.
        assert_eq!(sent.rebase_since(&sent, &fresh, &pending).edit(), None);
    }

    #[test]
    fn digest_conflict_matcher() {
        // pve-common PVE::Tools::assert_if_modified dies with
        // "detected modified configuration - file changed by other user?
        // Try again.\n", which the API answers as HTTP 500 with that text
        // as the status reason.
        assert!(is_digest_conflict(
            "detected modified configuration - file changed by other user? Try again."
        ));
        assert!(is_digest_conflict("File Changed By Other User"));
        assert!(is_digest_conflict("Detected Modified Configuration"));
        // The bare word is only a conflict as the refused `digest` field.
        assert!(!is_digest_conflict("invalid DIGEST"));
        assert!(!is_digest_conflict(
            "can't lock file '/var/lock/qemu-server/lock-101.conf'"
        ));
        assert!(!is_digest_conflict(""));

        let http = |status, reason: &str| ApiError::Http {
            host: "h".into(),
            status,
            reason: reason.into(),
        };
        assert!(conflict_error(&http(
            500,
            "detected modified configuration - file changed by other user? Try again."
        )));
        assert!(!conflict_error(&http(500, "VM is locked (backup)")));
        assert!(!conflict_error(&http(500, "digest mismatch")));
        assert!(!conflict_error(&http(
            400,
            "detected modified configuration - file changed by other user? Try again."
        )));
        let invalid = |field: &str, why: &str| ApiError::Invalid {
            host: "h".into(),
            reason: "Parameter verification failed.".into(),
            fields: BTreeMap::from([(field.to_owned(), why.to_owned())]),
        };
        assert!(conflict_error(&invalid("digest", "value does not match")));
        assert!(!conflict_error(&invalid("cores", "value must be >= 1")));
        assert!(!conflict_error(&ApiError::Timeout { host: "h".into() }));
    }

    /// The GPUI tests: a QEMU guest 101 on a canned server.
    mod gpui_tests {
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};

        use gpui::{
            AppContext, Entity, EntityInputHandler, Focusable, TestAppContext, VisualTestContext,
            WindowHandle,
        };
        use proxmox_api::test_support::{
            HttpRequest, HttpServer, Reply, ok, reply, self_signed, serve_http,
        };
        use proxmox_api::tls::Fingerprint;
        use proxmox_api::{MemorySecrets, Resource, SecretStore};

        use super::super::*;
        use crate::guest_detail::{GuestDetail, Section};
        use crate::runtime;
        use crate::settings::{ServerConfig, Settings};

        const UPID: &str = "UPID:pve1:00001234:00005678:65000000:qmconfig:101:root@pam!xorp:";
        /// What Proxmox answers a save whose digest is stale.
        const MODIFIED: &str =
            "500 detected modified configuration - file changed by other user? Try again.";

        fn config_json(digest: &str, memory: u32) -> String {
            format!(
                r#"{{"data":{{"digest":"{digest}","name":"web01","cores":2,"memory":"{memory}","onboot":1,"net0":"virtio=BC:24:11:AA:BB:CC,bridge=vmbr0","scsi0":"local-lvm:vm-101-disk-0,size=32G","ostype":"l26"}}}}"#
            )
        }

        fn config_with(digest: &str, cores: u32, memory: u32) -> String {
            config_json(digest, memory).replace("\"cores\":2", &format!("\"cores\":{cores}"))
        }

        #[derive(Default)]
        struct Canned {
            /// GET config answers in turn; the last one repeats.
            configs: Vec<String>,
            /// POST config answers in turn; the last one repeats.
            posts: Vec<(String, String)>,
            /// Tracked tasks answer stopped (OK), else running.
            task_done: bool,
        }

        fn answer(canned: &Mutex<Canned>, r: &HttpRequest) -> Reply {
            let mut canned = canned.lock().unwrap();
            let path = r.target.split('?').next().unwrap_or_default();
            fn next<T: Clone>(list: &mut Vec<T>) -> T {
                if list.len() > 1 {
                    list.remove(0)
                } else {
                    list[0].clone()
                }
            }
            if path.ends_with("/config") && r.method == "POST" {
                let (status, body): (String, String) = next(&mut canned.posts);
                reply(&status, &body)
            } else if path.ends_with("/config") {
                ok(&next(&mut canned.configs))
            } else if path.ends_with("/pending") {
                ok(r#"{"data":[{"key":"memory","value":4096,"pending":8192}]}"#)
            } else if path.ends_with("/status/current") {
                ok(r#"{"data":{"status":"running","uptime":60,"cpus":2,"agent":0}}"#)
            } else if path.ends_with("/version") {
                ok(r#"{"data":{"version":"9.0.3","release":"9.0","repoid":"x"}}"#)
            } else if path.ends_with("/cluster/resources") {
                ok(
                    r#"{"data":[{"id":"qemu/101","type":"qemu","node":"pve1","vmid":101,"name":"web01","status":"running","template":0}]}"#,
                )
            } else if path.ends_with("/cluster/status") || path.ends_with("/cluster/tasks") {
                ok(r#"{"data":[]}"#)
            } else if path.ends_with("/status") && path.contains("/tasks/") {
                if canned.task_done {
                    ok(&format!(
                        r#"{{"data":{{"status":"stopped","exitstatus":"OK","upid":"{UPID}"}}}}"#
                    ))
                } else {
                    ok(&format!(
                        r#"{{"data":{{"status":"running","upid":"{UPID}"}}}}"#
                    ))
                }
            } else {
                reply("404 Not Found", r#"{"data":null}"#)
            }
        }

        struct Env {
            _dir: tempfile::TempDir,
            canned: Arc<Mutex<Canned>>,
            server: HttpServer,
            servers: Entity<Servers>,
            data: Entity<DetailData>,
        }

        fn env(canned: Canned, cx: &mut TestAppContext) -> Env {
            cx.update(crate::keymap::bind_keys);
            let leaf = self_signed(&["pve.test"]);
            let canned = Arc::new(Mutex::new(canned));
            let handler = canned.clone();
            let server = runtime::tokio().block_on(serve_http(&leaf, move |r| answer(&handler, r)));
            let mut config = ServerConfig {
                id: "s1".into(),
                label: "Lab".into(),
                host: "127.0.0.1".into(),
                port: server.addr.port(),
                token_id: "root@pam!xorp".into(),
                cert_sha256: None,
                cert_system_trusted: false,
                node_overrides: BTreeMap::new(),
                guests: BTreeMap::new(),
            };
            config.record_trust(Fingerprint::of_der(&leaf.cert), false);
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("settings.json");
            let mut settings = Settings::default();
            settings.upsert_server(config);
            settings.save(&path).unwrap();
            let store: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
            let servers = cx.new(|cx| Servers::new(Some(path), store, cx));
            cx.run_until_parked();
            let guest = Resource::Guest {
                kind: GuestKind::Qemu,
                vmid: 101,
                node: "pve1".into(),
                name: Some("web01".into()),
                status: "running".into(),
                template: false,
                cpu: None,
                maxcpu: None,
                mem: None,
                maxmem: None,
                memhost: None,
                disk: None,
                maxdisk: None,
                netin: None,
                netout: None,
            };
            servers.update(cx, |s, cx| {
                s.set_client_for_test("s1", cx);
                s.set_resources_for_test("s1", vec![guest], cx);
            });
            let data = {
                let servers = servers.clone();
                cx.new(|cx| {
                    DetailData::new(
                        servers,
                        "s1".into(),
                        101,
                        GuestKind::Qemu,
                        "pve1".into(),
                        cx,
                    )
                })
            };
            data.update(cx, |d, cx| d.set_visible(true, cx));
            Env {
                _dir: dir,
                canned,
                server,
                servers,
                data,
            }
        }

        impl Env {
            /// A window showing just the section, once the config loaded.
            fn section(
                &self,
                cx: &mut TestAppContext,
            ) -> (WindowHandle<ConfigSection>, Entity<ConfigSection>) {
                let (servers, data) = (self.servers.clone(), self.data.clone());
                let window = cx.add_window(|_, cx| ConfigSection::new(servers, data, cx));
                let section = window.root(cx).unwrap();
                self.data.update(cx, |d, cx| d.want(DetailKind::Config, cx));
                wait(cx, "the config", |cx| {
                    section.read_with(cx, |s, _| s.form().is_some())
                });
                (window, section)
            }

            /// The bodies of the config saves sent so far.
            fn posts(&self) -> Vec<String> {
                self.server
                    .requests()
                    .iter()
                    .filter(|r| r.method == "POST" && r.target.ends_with("/config"))
                    .map(|r| String::from_utf8(r.body.clone()).unwrap())
                    .collect()
            }

            fn config_gets(&self) -> usize {
                self.server
                    .requests()
                    .iter()
                    .filter(|r| r.method == "GET" && r.target.ends_with("/config"))
                    .count()
            }

            fn busy(&self, cx: &TestAppContext) -> bool {
                self.servers
                    .read_with(cx, |s, _| s.state("s1").unwrap().pending.contains(&101))
            }

            fn stop(self, cx: &mut TestAppContext) {
                self.servers.update(cx, |s, cx| s.remove("s1", cx));
                cx.run_until_parked();
                runtime::tokio().block_on(self.server.stop());
            }
        }

        /// Runs GPUI until `done`, letting real requests on tokio answer.
        fn wait(
            cx: &mut TestAppContext,
            what: &str,
            mut done: impl FnMut(&mut TestAppContext) -> bool,
        ) {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                cx.run_until_parked();
                if done(cx) {
                    return;
                }
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn draw<V: 'static>(window: WindowHandle<V>, cx: &mut TestAppContext) {
            cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        }

        fn saved(section: &Entity<ConfigSection>, cx: &mut TestAppContext) {
            wait(cx, "the save", |cx| {
                section.read_with(cx, |s, _| s.saving.is_none())
            });
        }

        fn input_text(
            section: &Entity<ConfigSection>,
            field: Field,
            cx: &TestAppContext,
        ) -> String {
            section.read_with(cx, |s, cx| {
                let i = TEXT_FIELDS.iter().position(|f| *f == field).unwrap();
                s.inputs[i].read(cx).text().to_owned()
            })
        }

        /// A local refusal sends nothing; the server's per-field refusal
        /// shows under that field, and the guest isn't left busy.
        #[test]
        fn invalid_field_error_shows_under_field() {
            let mut cx = TestAppContext::single();
            let env = env(
                Canned {
                    configs: vec![config_json("d1", 4096)],
                    posts: vec![(
                        "400 Parameter verification failed.".into(),
                        r#"{"data":null,"errors":{"cores":"value must be >= 1"}}"#.into(),
                    )],
                    ..Canned::default()
                },
                &mut cx,
            );
            let (window, section) = env.section(&mut cx);
            draw(window, &mut cx);
            assert_eq!(input_text(&section, Field::Memory, &cx), "4096");
            section.update(&mut cx, |s, cx| {
                s.edit_form(|f| f.set_value(Field::Cores, "0"), cx);
                assert_eq!(
                    s.field_message(Field::Cores).as_deref(),
                    Some(CORES_INVALID)
                );
                s.save(cx);
                assert!(s.saving.is_none(), "refused locally");
            });
            cx.run_until_parked();
            assert!(env.posts().is_empty());

            section.update(&mut cx, |s, cx| {
                s.edit_form(|f| f.set_value(Field::Cores, "4"), cx);
                assert_eq!(s.field_message(Field::Cores), None);
                s.save(cx);
            });
            assert!(env.busy(&cx), "busy while the save is out");
            saved(&section, &mut cx);
            assert_eq!(env.posts(), vec!["digest=d1&cores=4".to_owned()]);
            section.read_with(&cx, |s, _| {
                assert_eq!(
                    s.field_message(Field::Cores).as_deref(),
                    Some("value must be >= 1")
                );
                assert_eq!(s.field_message(Field::Memory), None);
                assert_eq!(
                    s.notice(),
                    Some(&Notice::Failed("Parameter verification failed.".into()))
                );
                // The edit is still there to fix.
                assert_eq!(s.form().unwrap().value(Field::Cores), "4");
            });
            assert!(!env.busy(&cx));
            draw(window, &mut cx);
            env.stop(&mut cx);
        }

        /// Review Focus #3: the server's config changed between load and
        /// save. The refusal reloads, the user's cores stay on top of the
        /// server's new memory and digest, nothing is forced; saving again
        /// sends the new digest, and the QEMU task keeps the guest busy.
        #[test]
        fn conflict_reloads_and_keeps_edits() {
            let mut cx = TestAppContext::single();
            let env = env(
                Canned {
                    configs: vec![config_json("d1", 4096), config_json("d2", 8192)],
                    posts: vec![
                        (MODIFIED.into(), r#"{"data":null}"#.into()),
                        ("200 OK".into(), format!(r#"{{"data":"{UPID}"}}"#)),
                    ],
                    ..Canned::default()
                },
                &mut cx,
            );
            let (window, section) = env.section(&mut cx);
            draw(window, &mut cx);
            section.update(&mut cx, |s, cx| {
                s.edit_form(|f| f.set_value(Field::Cores, "4"), cx);
                s.save(cx);
            });
            saved(&section, &mut cx);
            wait(&mut cx, "the rebase", |cx| {
                section.read_with(cx, |s, _| s.form().unwrap().base().digest == "d2")
            });
            assert_eq!(env.posts(), vec!["digest=d1&cores=4".to_owned()]);
            assert_eq!(env.config_gets(), 2);
            section.read_with(&cx, |s, _| {
                assert_eq!(s.notice(), Some(&Notice::Conflict));
                assert_eq!(s.notice().unwrap().text(), CONFLICT_TEXT);
                let form = s.form().unwrap();
                assert_eq!(form.value(Field::Cores), "4");
                assert_eq!(form.value(Field::Memory), "8192");
                assert_eq!(
                    form.edit(),
                    Some(ConfigEdit {
                        digest: "d2".into(),
                        set: vec![("cores".into(), "4".into())],
                        delete: vec![],
                    })
                );
            });
            draw(window, &mut cx);
            assert_eq!(input_text(&section, Field::Cores, &cx), "4");
            assert_eq!(input_text(&section, Field::Memory, &cx), "8192");

            section.update(&mut cx, |s, cx| s.save(cx));
            saved(&section, &mut cx);
            assert_eq!(
                env.posts(),
                vec![
                    "digest=d1&cores=4".to_owned(),
                    "digest=d2&cores=4".to_owned()
                ]
            );
            let upid = Upid(UPID.into());
            assert!(env.busy(&cx), "busy until its task ends");
            assert!(
                env.servers
                    .read_with(&cx, |s, _| s.task_running("s1", &upid)),
                "the task is tracked for the tasks panel"
            );
            section.read_with(&cx, |s, cx| {
                assert_eq!(s.notice(), None);
                assert_eq!(s.sendable(cx).unwrap_err(), Some(BUSY_TEXT));
            });
            draw(window, &mut cx);
            env.stop(&mut cx);
        }

        /// Esc discards only with focus inside the section, and not while
        /// a field is composing.
        #[test]
        fn escape_discards_inside_config_only() {
            let mut cx = TestAppContext::single();
            let env = env(
                Canned {
                    configs: vec![config_json("d1", 4096)],
                    posts: vec![("200 OK".into(), format!(r#"{{"data":"{UPID}"}}"#))],
                    ..Canned::default()
                },
                &mut cx,
            );
            let (servers, data) = (env.servers.clone(), env.data.clone());
            let window = cx.add_window(|_, cx| GuestDetail::new(servers, data, cx));
            let detail = window.root(&mut cx).unwrap();
            detail.update(&mut cx, |d, cx| d.show_section(Section::Config, cx));
            let section = detail.read_with(&cx, |d, _| d.config().unwrap().clone());
            wait(&mut cx, "the config", |cx| {
                section.read_with(cx, |s, _| s.form().is_some())
            });
            draw(window, &mut cx);
            let cores = section.read_with(&cx, |s, _| s.inputs[1].clone());
            let mut vcx = VisualTestContext::from_window(window.into(), &cx);
            vcx.update(|window, cx| window.focus(&cores.focus_handle(cx), cx));
            vcx.simulate_keystrokes("cmd-a backspace");
            vcx.simulate_input("8");
            let value = |vcx: &mut VisualTestContext| {
                section.read_with(vcx, |s, _| s.form().unwrap().value(Field::Cores).to_owned())
            };
            assert_eq!(value(&mut vcx), "8");

            // Composing: Esc is the input method's.
            vcx.update(|window, cx| {
                cores.update(cx, |i, cx| {
                    i.replace_and_mark_text_in_range(None, "k", None, window, cx)
                })
            });
            vcx.simulate_keystrokes("escape");
            assert_eq!(value(&mut vcx), "8k");
            vcx.update(|window, cx| cores.update(cx, |i, cx| i.unmark_text(window, cx)));
            vcx.simulate_keystrokes("escape");
            assert_eq!(value(&mut vcx), "2");
            vcx.run_until_parked();
            assert_eq!(cores.read_with(&vcx, |i, _| i.text().to_owned()), "2");

            // Focus on the tab itself, outside the section: Esc does nothing.
            section.update(&mut vcx, |s, cx| {
                s.edit_form(|f| f.set_value(Field::Cores, "6"), cx)
            });
            let tab_focus = detail.read_with(&vcx, |d, cx| d.focus_handle(cx));
            vcx.update(|window, cx| window.focus(&tab_focus, cx));
            vcx.simulate_keystrokes("escape");
            assert_eq!(value(&mut vcx), "6");
            env.stop(&mut cx);
        }

        /// Edits made while a save's QEMU task runs survive its reload:
        /// only they are put back on the post-write config.
        #[test]
        fn edits_during_the_task_survive_its_reload() {
            let mut cx = TestAppContext::single();
            let env = env(
                Canned {
                    configs: vec![config_with("d1", 2, 4096), config_with("d2", 4, 4096)],
                    posts: vec![("200 OK".into(), format!(r#"{{"data":"{UPID}"}}"#))],
                    ..Canned::default()
                },
                &mut cx,
            );
            let (window, section) = env.section(&mut cx);
            section.update(&mut cx, |s, cx| {
                s.edit_form(|f| f.set_value(Field::Cores, "4"), cx);
                s.save(cx);
            });
            saved(&section, &mut cx);
            assert!(env.busy(&cx));
            section.update(&mut cx, |s, cx| {
                s.edit_form(|f| f.set_value(Field::Memory, "2048"), cx);
                assert_eq!(s.sendable(cx).unwrap_err(), Some(BUSY_TEXT));
            });
            draw(window, &mut cx);
            env.canned.lock().unwrap().task_done = true;
            wait(&mut cx, "the post-write reload", |cx| {
                cx.executor().advance_clock(Duration::from_secs(1));
                section.read_with(cx, |s, _| s.form().unwrap().base().digest == "d2")
            });
            section.read_with(&cx, |s, _| {
                let form = s.form().unwrap();
                assert_eq!(form.value(Field::Cores), "4");
                assert_eq!(form.value(Field::Memory), "2048");
                assert_eq!(
                    form.edit(),
                    Some(ConfigEdit {
                        digest: "d2".into(),
                        set: vec![("memory".into(), "2048".into())],
                        delete: vec![],
                    })
                );
                assert_eq!(s.notice(), None);
                assert!(!s.applied && s.sent.is_none());
            });
            draw(window, &mut cx);
            assert_eq!(input_text(&section, Field::Memory, &cx), "2048");
            env.stop(&mut cx);
        }

        /// A reload (⌘⇧R) that brings another digest under unsaved edits
        /// says so with the conflict copy; without edits it says nothing.
        #[test]
        fn reload_under_edits_shows_the_conflict() {
            let mut cx = TestAppContext::single();
            let env = env(
                Canned {
                    configs: vec![
                        config_json("d1", 4096),
                        config_json("d2", 8192),
                        config_json("d3", 16384),
                    ],
                    posts: vec![("200 OK".into(), format!(r#"{{"data":"{UPID}"}}"#))],
                    ..Canned::default()
                },
                &mut cx,
            );
            let (_window, section) = env.section(&mut cx);
            let reload = |digest: &'static str, cx: &mut TestAppContext| {
                env.data.update(cx, |d, cx| d.refresh_all(cx));
                wait(cx, "the reload", |cx| {
                    section.read_with(cx, |s, _| s.form().unwrap().base().digest == digest)
                });
            };
            reload("d2", &mut cx);
            section.read_with(&cx, |s, _| {
                assert_eq!(s.notice(), None);
                assert_eq!(s.form().unwrap().value(Field::Memory), "8192");
            });
            section.update(&mut cx, |s, cx| {
                s.edit_form(|f| f.set_value(Field::Cores, "4"), cx)
            });
            reload("d3", &mut cx);
            section.read_with(&cx, |s, _| {
                assert_eq!(s.notice(), Some(&Notice::Conflict));
                let form = s.form().unwrap();
                assert_eq!(form.value(Field::Cores), "4");
                assert_eq!(form.value(Field::Memory), "16384");
            });
            assert!(env.posts().is_empty(), "nothing is forced");
            env.stop(&mut cx);
        }
    }
}
