//! REST types of the sekimore-vm runtime: what the daemon answers on its per-user AF_UNIX socket.
//! JSON over HTTP/1.1. Shared by the CLI and other clients.
//!
//! Endpoints (provisional, version 1):
//!
//! | Method | Path | Answer |
//! |---|---|---|
//! | GET | `/v1/status` | [`Status`] |
//! | POST | `/v1/up` | [`Status`] once both VMs answer on their control channel; takes [`Up`] (no body: the defaults). A zone VM with a saved state is restored, see [`Resumed`] |
//! | POST | `/v1/vms/{zone}/suspend` | [`Status`] once the zone VM's state is on the disk and the rest is down; the daemon exits after answering. 400: not a zone VM that runs here (the gw VM is never saved); 409: it does not run |
//! | POST | `/v1/down` | [`Status`]; the daemon exits after answering |
//! | POST | `/v1/folders` | [`Status`] once the synced folders are those of the settings again |
//! | POST | `/v1/folders/answer` | `{}` once a [`FolderAnswer`] is taken |
//! | POST | `/v1/vms/gw/restart` | [`Status`] once the gw VM answers again; the zone VM and the relays keep running |
//! | POST | `/v1/zones/{zone}/exec` | a session in the zone's container, see [`enter`] |
//! | POST | `/v1/vms/gw/gateway` | [`GatewayAnswer`] to a [`GatewayCall`]: one request to sekimore-gw's own API, passed on as it is, with its query (`?after=N&limit=N`) |
//! | POST | `/v1/secrets/approved` | `{}`: these [`ApprovedSecrets`] and no others may be given to the gateway |
//! | POST | `/v1/secrets/login` | a sign-in to a forge ([`Login`]), one [`LoginEvent`] on a line, until it is done. Closing the connection stops it at once |
//! | POST | `/v1/secrets/logout` | [`LoggedOut`]: the token of a [`SecretId`] is not kept any more |
//! | POST | `/v1/credentials/approved` | `{}`: these [`ApprovedCredentials`], from the host's own copy of the approved rules, and no others may be given to the gateway |
//! | GET | `/v1/credentials` | [`CredentialStatus`] for each credential for a model provider: names, kinds, expiry, never values |
//! | POST | `/v1/credentials/set` | takes [`SetCredential`]; its [`CredentialStatus`] once the daemon has the value (in memory only) and has tried to give it to the gateway |
//! | POST | `/v1/credentials/clear` | takes [`ClearCredential`]; its [`CredentialStatus`] once the value is gone here and the gateway was told |
//! | POST | `/v1/vms/gw/gateway/keys` | `{}` once sekimore-gw takes its rules over its API, signed by one of [`GatewayKeys`], and no others |
//! | POST | `/v1/zones/bundles` | takes [`Bundles`]; a list of [`ZoneFiles`], once the gateway's files are in each zone's container, or why not |
//! | GET | `/v1/vms` | [`ZoneVms`]: every zone VM, the default one first |
//! | POST | `/v1/vms` | takes [`CreateVm`]; the new [`ZoneVm`]. 400: a name or size it cannot take; 409: the name is taken |
//! | POST | `/v1/vms/{name}/up` | the [`ZoneVm`] once it runs: a named zone VM, beside the others; the gw VM starts with the first. 400: not on this system yet; 404: no such zone VM; 409: it does not fit in memory, no slot is free, the gateway takes no tenants over its API, or another up or down is under way |
//! | POST | `/v1/vms/{name}/down` | the [`ZoneVm`] once it is stopped; the gw VM stops with the last zone VM |
//! | POST | `/v1/vms/{name}/rename` | takes [`RenameVm`]; the [`ZoneVm`] under its new name, with the same disk. 400: a name it cannot take; 404: no such zone VM; 409: the new name is taken, it runs, or it is the default one |
//! | DELETE | `/v1/vms/{name}` | [`Destroyed`]. 404: no such zone VM; 409: it runs, or it is the default one; 500: something stays, named in the error, and the zone VM with it |
//!
//! An error answers with a 4xx or 5xx status and an [`ErrorBody`].

use serde::{Deserialize, Serialize};

pub mod enter;

pub const PATH_STATUS: &str = "/v1/status";
pub const PATH_UP: &str = "/v1/up";
/// Waits until the containers can be used, or its time limit is over.
pub const PATH_READY: &str = "/v1/ready";
/// Waits until the wires are connected at both ends, or its time limit is over.
pub const PATH_WIRES: &str = "/v1/wires";

/// The body of [`PATH_READY`] and [`PATH_WIRES`], which they require. `{}`: all of it is waited
/// for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wait {
    /// Nothing is approved and the gateway has both zones closed. One that started so has no
    /// network for a zone, and its end of the wires is not connected until something is approved.
    #[serde(default)]
    pub closed: bool,
}
pub const PATH_DOWN: &str = "/v1/down";

/// The body of [`PATH_UP`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Up {
    /// Boot the zone VM from its disk and discard its saved state, if it has one.
    #[serde(default)]
    pub fresh: bool,
}

/// The path that saves a zone VM's state and stops it.
pub fn suspend_path(zone: &str) -> String {
    format!("{PATH_VMS}/{zone}/suspend")
}

/// The zone of a [`suspend_path`]; `None` for any other path. The name is not checked here.
pub fn suspend_of(path: &str) -> Option<&str> {
    path.strip_prefix(PATH_VMS)?
        .strip_prefix('/')?
        .strip_suffix("/suspend")
        .filter(|n| !n.is_empty() && !n.contains('/'))
}
pub const PATH_FOLDERS: &str = "/v1/folders";
pub const PATH_FOLDER_ANSWER: &str = "/v1/folders/answer";
pub const PATH_RESTART_GW: &str = "/v1/vms/gw/restart";
/// Starts the gw VM alone, when it does not run: no zone VM starts. Not under `/v1/vms/`, where a
/// daemon of before would take `gw` for the name of a zone VM.
pub const PATH_UP_GW: &str = "/v1/gw/up";
pub const PATH_GATEWAY: &str = "/v1/vms/gw/gateway";
pub const PATH_GATEWAY_KEYS: &str = "/v1/vms/gw/gateway/keys";
pub const PATH_BUNDLES: &str = "/v1/zones/bundles";
pub const PATH_SECRETS_APPROVED: &str = "/v1/secrets/approved";
pub const PATH_LOGIN: &str = "/v1/secrets/login";
pub const PATH_LOGOUT: &str = "/v1/secrets/logout";
pub const PATH_CREDENTIALS: &str = "/v1/credentials";
pub const PATH_CREDENTIALS_APPROVED: &str = "/v1/credentials/approved";
pub const PATH_CREDENTIALS_SET: &str = "/v1/credentials/set";
pub const PATH_CREDENTIALS_CLEAR: &str = "/v1/credentials/clear";
pub const PATH_PROXY: &str = "/v1/proxy";
pub const PATH_PROXY_PASSWORD: &str = "/v1/proxy/password";
/// The zone VMs: `GET` lists them, `POST` creates one; `DELETE` on [`PATH_VMS`]`/{name}` deletes one.
pub const PATH_VMS: &str = "/v1/vms";
/// The host config: `GET` lists every key ([`HostConfig`]), `POST` sets or unsets one
/// ([`SetConfig`], answered by [`ConfigChange`]). A wrong key or value is a 400.
pub const PATH_CONFIG: &str = "/v1/config";

/// The zone VM of a `DELETE` on `/v1/vms/{name}`; `None` for any other path. The name is not
/// checked here.
pub fn vm_of(path: &str) -> Option<&str> {
    path.strip_prefix(PATH_VMS)?
        .strip_prefix('/')
        .filter(|n| !n.is_empty() && !n.contains('/'))
}

/// The zone VM of a `POST` on `/v1/vms/{name}/rename`; `None` for any other path. The name is not
/// checked here.
pub fn renamed_of(path: &str) -> Option<&str> {
    path.strip_prefix(PATH_VMS)?
        .strip_prefix('/')?
        .strip_suffix("/rename")
        .filter(|n| !n.is_empty() && !n.contains('/'))
}

/// The zone VM and `up` or `down` of a `POST` on `/v1/vms/{name}/up` or `/down`; `None` for any
/// other path. The name is not checked here.
pub fn vm_action_of(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix(PATH_VMS)?.strip_prefix('/')?;
    let (name, action) = rest.split_once('/')?;
    (!name.is_empty() && matches!(action, "up" | "down")).then_some((name, action))
}

/// The zone VM that is there without being created: the one of a single project, as before zone
/// VMs had names. Commands without a name act on it.
pub const DEFAULT_VM: &str = "zone";

/// The state of one VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VmState {
    Stopped,
    Starting,
    Running,
    Stopping,
    Failed,
    /// Not running, with its state saved on the disk: the next `up` restores it ([`Saved`]).
    Suspended,
}

impl VmState {
    pub fn as_str(self) -> &'static str {
        match self {
            VmState::Stopped => "stopped",
            VmState::Starting => "starting",
            VmState::Running => "running",
            VmState::Stopping => "stopping",
            VmState::Failed => "failed",
            VmState::Suspended => "suspended",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmStatus {
    /// `gw` or `zone`.
    pub name: String,
    pub state: VmState,
    /// The VMM process (openvmm, vfkit), while it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// The guest answered on its control channel just now.
    pub ctl: bool,
    /// How the running VM was booted: `direct` (the image's kernel, loaded by the VMM) or `uefi`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot: Option<String>,
    /// The kernel of a direct boot (`uname -r`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel: Option<String>,
    /// A direct boot: Debian has this newer kernel, and only a new image brings it. The guest looks
    /// for it, so it is a hint: a guest that was taken over can keep it back or make it up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newer_kernel: Option<String>,
    /// When the guest last looked (Unix time, by the guest); absent: never, as far as it says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel_checked: Option<u64>,
    /// Why the VM failed, when it did; or, stopped or just restarted, that it did not
    /// power off by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub disk: String,
    /// The serial console's log file.
    pub console: String,
    /// A suspended zone VM: its saved state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved: Option<Saved>,
    /// What the `up` that started this zone VM did with its saved state, if it had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed: Option<Resumed>,
}

/// A zone VM's saved state, which the next `up` restores.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    /// When it was saved, Unix time.
    pub at: u64,
    /// Its size on the disk.
    pub bytes: u64,
}

/// What `up` did with a zone VM's saved state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resumed {
    /// When the state was saved, Unix time.
    pub saved_at: u64,
    /// `true`: restored, what ran in the VM runs on. `false`: the VM booted from its disk, what was
    /// in its memory is lost, its files are kept; the state is gone either way.
    pub restored: bool,
    /// Why it was not restored. Absent when `up` was asked to boot from the disk (`fresh`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// One wire: a cable between the gw VM and the zone VM, carried by a relay on the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireStatus {
    /// `a` or `b`.
    pub name: String,
    /// The vsock port both guests' forwarders connect to.
    pub port: u32,
    /// The wire's relay runs in the daemon and listens on both VMs' sockets.
    pub relay: bool,
    /// The gw VM's end is connected to the relay.
    pub gw: bool,
    /// The zone VM's end is connected to the relay.
    pub zone: bool,
    /// Frames carried gw to zone and zone to gw.
    pub frames: [u64; 2],
    /// Frames dropped, gw to zone and zone to gw: the other end was not connected, or it did not
    /// read and the frames waiting for it reached the relay's bound.
    pub dropped: [u64; 2],
    /// Malformed frames (a length outside 14..=65535), from gw and from zone. Each closes that end.
    pub bad: [u64; 2],
}

impl WireStatus {
    pub fn linked(&self) -> bool {
        self.relay && self.gw && self.zone
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonInfo {
    pub pid: u32,
    pub version: String,
    /// The pinned commit of the VMM the daemon starts (openvmm, or vfkit's source on macOS).
    /// The field keeps its first name.
    pub openvmm_commit: String,
    /// The VMM and its pinned version, e.g. `openvmm <commit>` or `vfkit v0.6.4 <commit>`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub vmm: String,
    /// Signatures of git with the person's ssh-agent.
    #[serde(default)]
    pub signing: Signing,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<SecretStatus>,
    /// The upstream proxy of the person's settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<ProxyStatus>,
    /// The credentials for model providers that the approved rules have, or that are set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credentials: Vec<CredentialStatus>,
}

/// The proxy that all of the gateway's connections go through. Its password is in no answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyStatus {
    /// Empty when the settings cannot be read
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Why nothing goes out through it now, and what to do
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// The answer to [`PATH_PROXY`]: the gateway was told which proxy the settings have, or that there
/// is none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyTold {
    /// `false`: its own file does not leave that to the host. Give it its keys again, then ask again.
    pub taken: bool,
}

/// The password for the proxy of the settings.
#[derive(Clone, Serialize, Deserialize)]
pub struct ProxyPassword {
    /// None: the one that is kept goes.
    pub value_base64: Option<zeroize::Zeroizing<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyPasswordKept {
    pub url: String,
    pub user: String,
    /// Where it is, or was
    pub place: String,
    /// There was one before
    pub before: bool,
    /// Why the gateway may still use the one before
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
}

/// The token for a forge, by the name the rules have for it. The token itself is in no answer.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SecretId {
    pub name: String,
    /// The forge, `github.com`
    pub host: String,
}

/// The secrets of the rules a person approved.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedSecrets {
    pub project: String,
    pub secrets: Vec<ApprovedSecret>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedSecret {
    /// The gateway's tenant
    pub zone: String,
    pub name: String,
    /// The forge it is for; none: for something this version has no sign-in for
    pub host: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretStatus {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Whose rules have it; empty: kept, but in no rules now
    pub zones: Vec<String>,
    /// There is a token
    pub kept: bool,
    /// Whose it is, by the forge
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    /// Why a zone gets nothing with it now, and what to do
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// The credentials for model providers of the approved rules (`model_credentials:`), as the host
/// read them from its own copy: the daemon gives a value for these hosts and no others.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedCredentials {
    pub project: String,
    pub credentials: Vec<ApprovedCredential>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedCredential {
    /// The gateway's tenant
    pub zone: String,
    pub name: String,
    /// `aws-sigv4`, `bearer` or `header`
    pub kind: String,
    /// Of `aws-sigv4`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// Of `header`: its name, in lower case
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    /// Where the rules send it, sorted
    pub hosts: Vec<String>,
}

/// A value for a credential: typed (`value_base64`, for `bearer` and `header`) or read from an
/// AWS profile on the host (`profile`, for `aws-sigv4`).
/// Its `Debug` has no value.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetCredential {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_base64: Option<zeroize::Zeroizing<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// After this nothing is given any more. None: a typed value for 7 days, a profile's until down
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_unix: Option<u64>,
}

impl std::fmt::Debug for SetCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetCredential")
            .field("name", &self.name)
            .field(
                "value_base64",
                &self.value_base64.as_ref().map(|_| "(hidden)"),
            )
            .field("profile", &self.profile)
            .field("expires_unix", &self.expires_unix)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearCredential {
    pub name: String,
}

/// One credential for a model provider. Never its value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialStatus {
    pub name: String,
    pub kind: String,
    /// Whose approved rules have it; empty: set, but in no rules now
    pub zones: Vec<String>,
    /// `set`, `missing`, `expiring` or `expired`
    pub state: String,
    /// Where the value comes from: `typed`, or `profile <name>`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// When what the gateway has now ends
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_unix: Option<u64>,
    /// The variables the zones' containers get for it
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variables: Vec<String>,
    /// Where the approved rules send it, in all of its zones, sorted; empty: in no rules now.
    /// A program that gives a value it keeps for one provider checks these first
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<String>,
    /// Of `header`: the header's names in the approved rules, in lower case and sorted; more than
    /// one when its zones send it under different names
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<String>,
    /// Why a zone gets nothing with it now, and what to do
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Login {
    #[serde(flatten)]
    pub id: SecretId,
    pub client_id: String,
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
pub enum LoginEvent {
    /// The person opens the page and types the code.
    Device {
        url: String,
        code: String,
        expires_secs: u64,
    },
    Alive,
    /// The token is kept, and the gateway takes it from the next request on.
    Stored {
        place: String,
        missing_scopes: Vec<String>,
        extra_scopes: Vec<String>,
        /// What did not work after that
        note: Option<String>,
    },
    Who {
        login: Option<String>,
        note: Option<String>,
    },
    Failed {
        why: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoggedOut {
    /// There was one
    pub kept: bool,
    /// Why the gateway may still have it
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    /// Why the key store still has it. It is given to nobody all the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signing {
    pub on: bool,
    /// Why it is off or, while it is on, why no signature is given now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// `None` when no daemon runs (the CLI fills in stopped VMs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon: Option<DaemonInfo>,
    pub vms: Vec<VmStatus>,
    pub wires: Vec<WireStatus>,
    /// The folders of the host that are synced, or cannot be.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<FolderStatus>,
    /// The zone VM's sizes: of the running one, or for its next start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sizes: Option<ZoneSizes>,
    /// What a person has to know, a sentence each (little space on the host, a size that was not
    /// reached). Some are from inside the zone VM.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// In the answers to [`PATH_READY`] and [`PATH_WIRES`] only: the wires that are not connected and
    /// (the first of them) the containers that could not be used within the time limit, each with why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_ready: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FolderState {
    /// The zone VM does not run.
    #[default]
    Stopped,
    /// No connection to the zone's side yet, or not now.
    Waiting,
    Syncing,
    Synced,
    /// Waits for an answer to `question`.
    Paused,
    /// `error` says why nothing is synced.
    Failed,
    /// The settings cannot be followed; `error` says why.
    Refused,
}

/// One folder that is synced with the zones' `/work`. Every string may be printed as it is.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FolderStatus {
    /// Empty, with an `error`: the settings as a whole.
    pub project: String,
    pub name: String,
    /// The folder on the host.
    pub host: String,
    /// The zone's, as a full path there.
    #[serde(default)]
    pub vm: String,
    pub state: FolderState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Files and directories that are the same on both sides.
    pub synced: usize,
    pub pending: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<FolderQuestion>,
    /// The first of the copies made of files that both sides changed.
    #[serde(default)]
    pub conflicts: Vec<String>,
    pub conflict_count: usize,
    /// The first of what stays on its side, each with why.
    #[serde(default)]
    pub skipped: Vec<(String, String)>,
    pub skipped_count: usize,
    /// Names that are never synced and are in the person's folder, and how often each is there.
    #[serde(default)]
    pub left_out: Vec<(String, usize)>,
    /// Bytes of replaced and removed files kept on the host.
    pub history: u64,
    /// When both sides were last seen to be the same (Unix time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync: Option<u64>,
}

/// What a paused folder waits for: may these files be deleted or replaced?
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderQuestion {
    /// Names exactly these changes.
    pub id: String,
    pub on_host: usize,
    pub in_vm: usize,
    /// How many of both are deletes.
    pub deleted: usize,
    /// How many of those on the host are conflicts: the file stays under another name.
    pub conflicts: usize,
    /// What was done without a question just before.
    pub lately: usize,
    /// The zone's folder is a new one.
    pub new_in_vm: bool,
    /// The host's folder is another one than before.
    #[serde(default)]
    pub new_on_host: bool,
    /// The record of what both sides had could not be read.
    pub record_lost: bool,
    pub all_gone: bool,
    /// Older versions of the person's would leave the history.
    pub history_full: bool,
    /// The first of the paths.
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FolderChoice {
    Apply,
    /// Put the files back on the side that changed them.
    Restore,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderAnswer {
    pub project: String,
    pub folder: String,
    /// The question it answers.
    pub id: String,
    pub answer: FolderChoice,
}

/// The zone VM's sizes and what of them each container gets (its limits). MiB.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneSizes {
    pub memory_mib: u64,
    pub cpus: u32,
    /// What the disk may grow to. It is a sparse file.
    pub disk_mib: u64,
    /// `/work`, which both containers have.
    pub work_mib: u64,
    pub sandbox: ContainerSizes,
    pub trusted: ContainerSizes,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerSizes {
    pub memory_mib: u64,
    pub cpus: u32,
    pub processes: u32,
    /// Its root, its home and its nested containers.
    pub disk_mib: u64,
}

/// One zone VM. Its name is the caller's; the runtime keeps its disk and sockets under an id of its
/// own, so a name is never a path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneVm {
    pub name: String,
    /// The one that is there without being created ([`DEFAULT_VM`]).
    pub default: bool,
    pub state: VmState,
    /// Memory for its next start, MiB; `None`: decided at that start from this computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mib: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u32>,
    /// What its disk may grow to, MiB; `None` as for the memory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_mib: Option<u64>,
    /// Its disk file; it is made at the first start.
    pub disk: String,
    /// The disk file is there.
    pub disk_made: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneVms {
    pub vms: Vec<ZoneVm>,
}

/// A new zone VM. Sizes left out are decided at its start from this computer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateVm {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mib: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_mib: Option<u64>,
}

/// Another name for a zone VM that does not run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameVm {
    pub to: String,
}

/// A zone VM is gone, with its disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Destroyed {
    pub name: String,
    /// What was removed with it (its folder of disks and logs), as full paths.
    pub removed: Vec<String>,
}

/// A request to sekimore-gw in the gw VM. The runtime does not read it: what rules are, and who
/// approved them, is between the caller and the gateway.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayCall {
    pub method: String,
    /// `/v1/...`, and for a `GET` a query of `name=digits` joined by `&`, as in
    /// `/v1/records/tenant/sandbox/dns?after=10&limit=100`.
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayAnswer {
    pub code: u16,
    pub body: serde_json::Value,
}

/// Whether a person has approved rules. Without them each container is left with none of the
/// gateway's files, whatever the gateway says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bundles {
    pub approved: bool,
}

/// What a zone's container has from the gateway: its certificate, settings and command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneFiles {
    pub zone: String,
    /// How many; 0 while the gateway has no rules for the zone.
    pub files: usize,
    /// Why they are not there, or not taken in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The public keys whose approvals the gateway takes (`ed25519:<base64>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayKeys {
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: String,
}

/// The answer to `GET` [`PATH_CONFIG`]: every key, in their order. A key with a name in it
/// (`projects.<project>.trusted.add`) is listed with a placeholder, and once more for each name
/// that has it set.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HostConfig {
    pub keys: Vec<ConfigKey>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ConfigKey {
    pub key: String,
    /// text, bool, count, size, list or entries.
    pub kind: String,
    /// What holds while it is not set, for a person.
    pub default: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
    /// When it was set: seconds since 1970 (UTC).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed: Option<i64>,
}

/// The body of `POST` [`PATH_CONFIG`]. No value unsets the key.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SetConfig {
    pub key: String,
    #[serde(default)]
    pub value: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigChange {
    /// As it is kept: `forges."ghes.example".scopes`.
    pub key: String,
    /// False: it was so already.
    pub changed: bool,
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_value_to_set_is_not_in_its_debug() {
        let s = super::SetCredential {
            name: "anthropic".into(),
            value_base64: Some(zeroize::Zeroizing::new("c2stc2VjcmV0".into())),
            profile: None,
            expires_unix: None,
        };
        let d = format!("{s:?}");
        assert!(d.contains("anthropic") && d.contains("(hidden)"), "{d}");
        assert!(!d.contains("c2stc2VjcmV0"), "{d}");
    }

    use super::*;

    #[test]
    fn states_are_lowercase_words() {
        for s in [
            VmState::Stopped,
            VmState::Starting,
            VmState::Running,
            VmState::Stopping,
            VmState::Failed,
            VmState::Suspended,
        ] {
            let j = serde_json::to_string(&s).unwrap();
            assert_eq!(j, format!("\"{}\"", s.as_str()));
            assert_eq!(serde_json::from_str::<VmState>(&j).unwrap(), s);
        }
    }

    #[test]
    fn status_round_trips_and_omits_empty_fields() {
        let st = Status {
            daemon: None,
            vms: vec![VmStatus {
                name: "gw".into(),
                state: VmState::Stopped,
                pid: None,
                ctl: false,
                boot: None,
                kernel: None,
                newer_kernel: None,
                kernel_checked: None,
                error: None,
                disk: "d".into(),
                console: "c".into(),
                saved: None,
                resumed: None,
            }],
            wires: vec![],
            folders: vec![],
            sizes: None,
            notes: vec![],
            not_ready: vec![],
        };
        let j = serde_json::to_string(&st).unwrap();
        assert!(
            !j.contains("pid")
                && !j.contains("boot")
                && !j.contains("error")
                && !j.contains("daemon")
                && !j.contains("saved")
                && !j.contains("resumed")
        );
        assert_eq!(serde_json::from_str::<Status>(&j).unwrap(), st);
    }

    #[test]
    fn a_zone_vm_is_named_by_one_part_of_the_path() {
        assert_eq!(vm_of("/v1/vms/shop"), Some("shop"));
        assert_eq!(renamed_of("/v1/vms/shop/rename"), Some("shop"));
        assert_eq!(vm_action_of("/v1/vms/shop/up"), Some(("shop", "up")));
        assert_eq!(vm_action_of("/v1/vms/shop/down"), Some(("shop", "down")));
        for p in [
            "/v1/vms/up",
            "/v1/vms//up",
            "/v1/vms/a/b/up",
            "/v1/vms/gw/restart",
            "/v1/up",
        ] {
            assert_eq!(vm_action_of(p), None, "{p}");
        }
        for p in [
            "/v1/vms/rename",
            "/v1/vms//rename",
            "/v1/vms/a/b/rename",
            "/v1/vms/a/renamex",
            "/v1/vms/a",
        ] {
            assert_eq!(renamed_of(p), None, "{p}");
        }
        for p in [
            "/v1/vms",
            "/v1/vms/",
            "/v1/vms/gw/restart",
            "/v1/vmsx/a",
            "/v1/vms//a",
        ] {
            assert_eq!(vm_of(p), None, "{p}");
        }
    }

    #[test]
    fn a_zone_is_suspended_by_its_own_path() {
        assert_eq!(suspend_path("zone"), "/v1/vms/zone/suspend");
        assert_eq!(suspend_of("/v1/vms/zone/suspend"), Some("zone"));
        for p in [
            "/v1/vms/suspend",
            "/v1/vms//suspend",
            "/v1/vms/a/b/suspend",
            "/v1/vms/zone/suspended",
            "/v1/vms/zone",
        ] {
            assert_eq!(suspend_of(p), None, "{p}");
        }
    }

    #[test]
    fn a_wire_is_linked_only_with_the_relay_and_both_ends() {
        let mut w = WireStatus {
            name: "a".into(),
            port: 1024,
            relay: true,
            gw: true,
            zone: true,
            frames: [0; 2],
            dropped: [0; 2],
            bad: [0; 2],
        };
        assert!(w.linked());
        w.zone = false;
        assert!(!w.linked());
        w.zone = true;
        w.relay = false;
        assert!(!w.linked());
    }
}
