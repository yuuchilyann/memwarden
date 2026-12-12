//! Groups processes into applications and assigns each a category.

use std::collections::HashMap;

use crate::activity::Status;
use crate::growth::Growth;
use crate::process::ProcessInfo;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Category {
    System,
    Security,
    VirtualMachine,
    Service,
    Browser,
    WebApp,
    Application,
}

impl Category {
    pub const ALL: [Category; 7] = [
        Category::Application,
        Category::WebApp,
        Category::Browser,
        Category::Service,
        Category::VirtualMachine,
        Category::Security,
        Category::System,
    ];

    /// Translation key of the category name.
    pub fn label_key(self) -> &'static str {
        match self {
            Category::System => "category.system",
            Category::Security => "category.security",
            Category::VirtualMachine => "category.vm",
            Category::Service => "category.service",
            Category::Browser => "category.browser",
            Category::WebApp => "category.webapp",
            Category::Application => "category.application",
        }
    }

    /// Whether apps of this category may be reported as idle. System parts,
    /// security software, VMs and services are never suggested.
    pub fn idle_candidate(self) -> bool {
        matches!(self, Category::Browser | Category::WebApp | Category::Application)
    }
}

// Lower-case executable names. Extend these lists rather than adding special cases.
const SYSTEM: &[&str] = &[
    "system", "registry", "secure system", "memory compression", "smss.exe", "csrss.exe",
    "wininit.exe", "winlogon.exe", "services.exe", "lsass.exe", "lsaiso.exe", "svchost.exe",
    "dwm.exe", "fontdrvhost.exe", "sihost.exe", "ctfmon.exe", "taskhostw.exe", "runtimebroker.exe",
    "searchindexer.exe", "searchhost.exe", "spoolsv.exe", "conhost.exe", "dllhost.exe",
    "audiodg.exe", "wudfhost.exe", "explorer.exe", "shellexperiencehost.exe",
    "startmenuexperiencehost.exe", "textinputhost.exe", "lockapp.exe", "applicationframehost.exe",
    "systemsettings.exe", "wmiprvse.exe", "dashost.exe", "smartscreen.exe",
];
const SECURITY: &[&str] = &[
    "msmpeng.exe", "nissrv.exe", "mpdefendercoreservice.exe", "securityhealthservice.exe",
    "securityhealthsystray.exe", "avp.exe", "avpui.exe", "adguardsvc.exe", "adguard.exe",
    "mbamservice.exe", "mbam.exe", "ekrn.exe", "bdservicehost.exe", "ccsvchst.exe",
    "glasswire.exe", "gwctlsrv.exe",
];
// vmms.exe (Hyper-V Virtual Machine Management) and wslservice.exe (WSL) manage
// VMs like vmcompute.exe; non-administrators cannot open them either.
const VIRTUAL_MACHINE: &[&str] = &[
    "vmmem", "vmmemcmzygote", "vmmemwsl", "vmwp.exe", "vmcompute.exe", "vmms.exe", "wslservice.exe",
    "virtualboxvm.exe", "vboxsvc.exe", "vmware-vmx.exe", "qemu-system-x86_64.exe",
];
const BROWSER: &[&str] = &[
    "chrome.exe", "msedge.exe", "firefox.exe", "brave.exe", "opera.exe", "vivaldi.exe",
    "whale.exe", "arc.exe", "thorium.exe", "librewolf.exe", "waterfox.exe",
];
const WEBVIEW2: &str = "msedgewebview2.exe";

/// Whether `name` is a known virtual machine process.
pub fn is_virtual_machine(name: &str) -> bool {
    VIRTUAL_MACHINE.contains(&name.to_ascii_lowercase().as_str())
}

/// Process that holds a virtual machine's guest memory (Hyper-V, WSL 2, sandboxes).
pub fn is_guest_memory(name: &str) -> bool {
    name.to_ascii_lowercase().starts_with("vmmem")
}

/// All processes of one application (one executable name).
#[derive(Clone)]
pub struct AppUsage {
    pub name: String,
    pub category: Category,
    pub count: usize,
    pub private: u64,
    pub working_set: u64,
    /// Process instances as `(pid, start time)`.
    pub instances: Vec<(u32, u64)>,
    /// Per-process details, in the same order as `instances`.
    pub procs: Vec<ProcDetail>,
    /// Share of total CPU capacity, as in Task Manager. Set by the activity tracker.
    pub cpu_pct: f32,
    pub status: Status,
    /// Memory priority lowered by memwarden. Set by the priority governor.
    pub lowered: bool,
    /// Has an active audio session (playing or recording). Set by the activity tracker.
    pub audio: bool,
    /// Set by the growth tracker when private memory keeps growing.
    pub growth: Option<Growth>,
}

/// One process of an application, for the expandable process tree.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcDetail {
    pub pid: u32,
    /// Start time in FILETIME ticks.
    pub created: u64,
    pub parent_pid: u32,
    /// Executable name when it differs from the application's (WebView2 helpers).
    pub exe: Option<String>,
    pub private: u64,
    pub working_set: u64,
    /// Share of total CPU capacity. Set by the activity tracker.
    pub cpu_pct: f32,
    /// Figures come from the system process list, since the process could not be opened.
    pub listed: bool,
}

struct Group {
    app: AppUsage,
    web_engine: bool,
    all_services: bool,
}

/// Groups readable processes by executable name, sorted by private bytes.
/// WebView2 helpers are counted under the application that hosts them.
/// Also returns how many processes could not be read.
pub fn group(procs: &[ProcessInfo]) -> (Vec<AppUsage>, usize) {
    let by_pid: HashMap<u32, &ProcessInfo> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut groups: HashMap<String, Group> = HashMap::new();
    let mut denied = 0usize;

    for p in procs {
        let Some(stats) = &p.stats else {
            denied += 1;
            continue;
        };
        let (name, via_webview2) = owner(p, &by_pid);
        let g = groups.entry(name.to_lowercase()).or_insert_with(|| Group {
            app: AppUsage {
                name: name.to_owned(),
                category: Category::Application,
                count: 0,
                private: 0,
                working_set: 0,
                instances: Vec::new(),
                procs: Vec::new(),
                cpu_pct: 0.0,
                status: Status::Active,
                lowered: false,
                audio: false,
                growth: None,
            },
            web_engine: false,
            all_services: true,
        });
        g.app.count += 1;
        g.app.private += stats.private;
        g.app.working_set += stats.working_set;
        g.app.instances.push((p.pid, stats.created));
        g.app.procs.push(ProcDetail {
            pid: p.pid,
            created: stats.created,
            parent_pid: p.parent_pid,
            exe: (!p.name.eq_ignore_ascii_case(name)).then(|| p.name.clone()),
            private: stats.private,
            working_set: stats.working_set,
            cpu_pct: 0.0,
            listed: stats.listed,
        });
        g.web_engine |= stats.chromium_child || via_webview2;
        g.all_services &= p.session == Some(0);
    }

    let mut apps: Vec<AppUsage> = groups
        .into_values()
        .map(|mut g| {
            g.app.category = categorize(&g.app.name, g.web_engine, g.all_services);
            g.app
        })
        .collect();
    apps.sort_by_key(|a| std::cmp::Reverse(a.private));
    (apps, denied)
}

/// Private working set of one application, for the composition bar.
#[derive(Clone, Debug, PartialEq)]
pub struct Resident {
    pub name: String,
    pub category: Category,
    /// Processes whose private working set is known.
    pub count: usize,
    pub private_ws: u64,
}

/// Groups every process whose private working set is known by application,
/// with the same rules as `group` (executable name, WebView2 under its host),
/// sorted largest first. Unlike `group` this includes processes that cannot
/// be opened: the figure comes from the system process list, so it only adds
/// to the composition bar and gives them no row or action.
pub fn residents(procs: &[ProcessInfo]) -> Vec<Resident> {
    let by_pid: HashMap<u32, &ProcessInfo> = procs.iter().map(|p| (p.pid, p)).collect();
    // (resident, web engine, all in session 0)
    let mut groups: HashMap<String, (Resident, bool, bool)> = HashMap::new();
    for p in procs {
        let Some(private_ws) = p.private_ws else { continue };
        let (name, via_webview2) = owner(p, &by_pid);
        let g = groups.entry(name.to_lowercase()).or_insert_with(|| {
            let r = Resident { name: name.to_owned(), category: Category::Application, count: 0, private_ws: 0 };
            (r, false, true)
        });
        g.0.count += 1;
        g.0.private_ws += private_ws;
        g.1 |= via_webview2 || p.stats.as_ref().is_some_and(|s| s.chromium_child);
        g.2 &= p.session == Some(0);
    }
    let mut out: Vec<Resident> = groups
        .into_values()
        .map(|(mut r, web_engine, all_services)| {
            r.category = categorize(&r.name, web_engine, all_services);
            r
        })
        .collect();
    // Name breaks ties so the order is stable between samples.
    out.sort_by(|a, b| b.private_ws.cmp(&a.private_ws).then_with(|| a.name.cmp(&b.name)));
    out
}

/// The application each process belongs to, by PID, with the same rules as
/// `group` (executable name, WebView2 under its host). For the physical page
/// map, which names the owners of private pages.
pub fn app_names(procs: &[ProcessInfo]) -> HashMap<u32, String> {
    let by_pid: HashMap<u32, &ProcessInfo> = procs.iter().map(|p| (p.pid, p)).collect();
    procs.iter().map(|p| (p.pid, owner(p, &by_pid).0.to_owned())).collect()
}

/// Name of the application a process belongs to; for WebView2 helpers this is
/// the first non-WebView2 ancestor. The flag tells whether attribution happened.
fn owner<'a>(p: &'a ProcessInfo, by_pid: &HashMap<u32, &'a ProcessInfo>) -> (&'a str, bool) {
    if !p.name.eq_ignore_ascii_case(WEBVIEW2) {
        return (&p.name, false);
    }
    let mut cur = p;
    for _ in 0..16 {
        let Some(&parent) = by_pid.get(&cur.parent_pid) else { break };
        // A parent started after its child means the PID was reused by another process.
        let reused = match (&parent.stats, &cur.stats) {
            (Some(ps), Some(cs)) => ps.created > cs.created,
            _ => false,
        };
        if parent.pid == cur.pid || reused {
            break;
        }
        if !parent.name.eq_ignore_ascii_case(WEBVIEW2) {
            return (&parent.name, true);
        }
        cur = parent;
    }
    (&p.name, false)
}

fn categorize(name: &str, web_engine: bool, all_services: bool) -> Category {
    let n = name.to_ascii_lowercase();
    let is = |list: &[&str]| list.contains(&n.as_str());
    if is(SYSTEM) {
        Category::System
    } else if is(SECURITY) {
        Category::Security
    } else if is(VIRTUAL_MACHINE) {
        Category::VirtualMachine
    } else if is(BROWSER) {
        Category::Browser
    } else if all_services {
        Category::Service
    } else if web_engine {
        Category::WebApp
    } else {
        Category::Application
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::ProcStats;

    fn proc(pid: u32, parent: u32, name: &str, session: u32, created: u64, chromium: bool) -> ProcessInfo {
        ProcessInfo {
            pid,
            parent_pid: parent,
            name: name.into(),
            session: Some(session),
            stats: Some(ProcStats {
                private: 100,
                working_set: 50,
                created,
                cpu_time: 0,
                io_bytes: 0,
                chromium_child: chromium,
                listed: false,
            }),
            private_ws: Some(40),
        }
    }

    fn find<'a>(apps: &'a [AppUsage], name: &str) -> Option<&'a AppUsage> {
        apps.iter().find(|a| a.name.eq_ignore_ascii_case(name))
    }

    #[test]
    fn webview2_is_counted_under_its_host() {
        let procs = [
            proc(10, 1, "ms-teams.exe", 1, 100, false),
            proc(11, 10, "msedgewebview2.exe", 1, 110, false),
            proc(12, 11, "msedgewebview2.exe", 1, 120, false),
        ];
        let (apps, denied) = group(&procs);
        assert_eq!(denied, 0);
        assert!(find(&apps, WEBVIEW2).is_none());
        let teams = find(&apps, "ms-teams.exe").unwrap();
        assert_eq!(teams.count, 3);
        assert_eq!(teams.private, 300);
        assert_eq!(teams.category, Category::WebApp);
        let pids: Vec<u32> = teams.procs.iter().map(|d| d.pid).collect();
        assert_eq!(pids, [10, 11, 12], "WebView2 details follow their owner");
        assert_eq!(teams.procs[0].exe, None);
        assert_eq!(teams.procs[1].exe.as_deref(), Some("msedgewebview2.exe"));
        assert_eq!(teams.procs[2].parent_pid, 11);
    }

    #[test]
    fn reused_parent_pid_is_not_an_owner() {
        // The "parent" started after the child, so PID 10 was reused.
        let procs = [proc(10, 1, "notepad.exe", 1, 500, false), proc(11, 10, "msedgewebview2.exe", 1, 110, false)];
        let (apps, _) = group(&procs);
        assert!(find(&apps, WEBVIEW2).is_some());
        assert_eq!(find(&apps, "notepad.exe").unwrap().count, 1);
    }

    #[test]
    fn electron_children_make_a_web_app() {
        let procs = [proc(20, 1, "Claude.exe", 1, 1, false), proc(21, 20, "claude.exe", 1, 2, true)];
        let (apps, _) = group(&procs);
        assert_eq!(apps.len(), 1, "names are grouped case-insensitively");
        assert_eq!(apps[0].category, Category::WebApp);
    }

    #[test]
    fn categories_follow_lists_then_session() {
        assert_eq!(categorize("svchost.exe", false, true), Category::System);
        assert_eq!(categorize("MsMpEng.exe", false, true), Category::Security);
        assert_eq!(categorize("vmmem", false, false), Category::VirtualMachine);
        assert_eq!(categorize("WslService.exe", false, true), Category::VirtualMachine);
        assert_eq!(categorize("vmms.exe", false, true), Category::VirtualMachine);
        assert!(is_virtual_machine("vmmemWSL") && is_virtual_machine("vmmemCmZygote"));
        assert!(!is_virtual_machine("wslhost.exe"));
        assert!(is_guest_memory("vmmemWSL") && !is_guest_memory("vmwp.exe"));
        assert_eq!(categorize("chrome.exe", true, false), Category::Browser);
        assert_eq!(categorize("someservice.exe", false, true), Category::Service);
        assert_eq!(categorize("notepad.exe", false, false), Category::Application);
    }

    #[test]
    fn only_user_facing_categories_are_idle_candidates() {
        let candidates: Vec<_> = Category::ALL.into_iter().filter(|c| c.idle_candidate()).collect();
        assert_eq!(candidates, [Category::Application, Category::WebApp, Category::Browser]);
    }

    #[test]
    fn residents_include_unreadable_processes() {
        let mut protected = proc(30, 1, "MsMpEng.exe", 0, 1, false);
        protected.stats = None;
        let mut unknown = proc(31, 1, "gone.exe", 1, 1, false);
        unknown.private_ws = None;
        let procs = [
            proc(10, 1, "ms-teams.exe", 1, 100, false),
            proc(11, 10, "msedgewebview2.exe", 1, 110, false),
            protected,
            unknown,
        ];
        let residents = residents(&procs);
        let names: Vec<&str> = residents.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["ms-teams.exe", "MsMpEng.exe"], "largest first; unknown figures are left out");
        assert_eq!(residents[0].count, 2, "WebView2 counts under its host");
        assert_eq!(residents[0].private_ws, 80);
        assert_eq!(residents[0].category, Category::WebApp);
        assert_eq!(residents[1].category, Category::Security);
        let (apps, denied) = group(&procs);
        assert!(find(&apps, "MsMpEng.exe").is_none() && denied == 1, "the table still leaves unreadable processes out");
    }

    #[test]
    fn app_names_follow_the_grouping_rules() {
        let procs = [
            proc(10, 1, "ms-teams.exe", 1, 100, false),
            proc(11, 10, "msedgewebview2.exe", 1, 110, false),
            proc(12, 11, "msedgewebview2.exe", 1, 120, false),
            proc(20, 1, "notepad.exe", 1, 500, false),
            proc(21, 20, "msedgewebview2.exe", 1, 110, false),
        ];
        let names = app_names(&procs);
        assert_eq!(names[&11], "ms-teams.exe");
        assert_eq!(names[&12], "ms-teams.exe", "through a WebView2 parent");
        assert_eq!(names[&20], "notepad.exe");
        assert_eq!(names[&21], "msedgewebview2.exe", "a reused parent PID is not an owner");
    }

    #[test]
    fn unreadable_processes_are_counted() {
        let mut p = proc(30, 1, "protected.exe", 0, 1, false);
        p.stats = None;
        let (apps, denied) = group(&[p]);
        assert!(apps.is_empty());
        assert_eq!(denied, 1);
    }
}
