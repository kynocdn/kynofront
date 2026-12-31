use super::CertsNewTemplate;
use super::DnsProvidersEditTemplate;
use super::DnsProvidersNewTemplate;
use super::DomainsEditTemplate;
use super::DomainsNewTemplate;
use super::LoginTemplate;
use super::NotFoundTemplate;
use super::SettingsTemplate;
use super::SiteDomainsTemplate;
use super::SitesEditTemplate;
use super::SitesNewTemplate;
use super::SitesTableView;
use super::TunnelsEditTemplate;
use super::TunnelsNewTemplate;
use super::dashboard::ActivityRow;
use super::dashboard::DashboardTemplate;
use super::relative_time;
use super::settings::BadbotsSettingsView;
use super::settings::ConsoleApiView;
use super::settings::ConsoleStatusView;
use super::settings::LogDirsView;
use super::settings::LogRetentionView;
use crate::i18n::Lang;
use crate::templates::sites::SiteProviderView;
use askama::Template;
use chrono::{Duration, Utc};
use kyno_core::ChannelState;
use kyno_core::credential::Secret;
use kyno_core::ratelimit::RateLimitPolicy;
use kyno_core::types::Domain;
use kyno_core::types::HostMode;
use kyno_core::types::Site;

#[test]
fn relative_time_buckets() {
    let now = Utc::now();
    // The English wording must not change.
    assert_eq!(
        relative_time(now - Duration::seconds(5), now, Lang::En),
        "5s ago"
    );
    assert_eq!(
        relative_time(now - Duration::seconds(59), now, Lang::En),
        "59s ago"
    );
    assert_eq!(
        relative_time(now - Duration::seconds(60), now, Lang::En),
        "1m ago"
    );
    assert_eq!(
        relative_time(now - Duration::minutes(59), now, Lang::En),
        "59m ago"
    );
    assert_eq!(
        relative_time(now - Duration::minutes(60), now, Lang::En),
        "1h ago"
    );
    assert_eq!(
        relative_time(now - Duration::hours(23), now, Lang::En),
        "23h ago"
    );
    assert_eq!(
        relative_time(now - Duration::hours(24), now, Lang::En),
        "1d ago"
    );
    assert_eq!(
        relative_time(now - Duration::days(30), now, Lang::En),
        "30d ago"
    );
    // Clock skew falls back to a literal string rather than printing
    // a negative number.
    assert_eq!(
        relative_time(now + Duration::seconds(10), now, Lang::En),
        "in the future"
    );
}

#[test]
fn relative_time_buckets_in_every_language() {
    let now = Utc::now();
    // Every language renders the same buckets; only the wording
    // differs. The English wording is pinned by
    // `relative_time_buckets`, the Chinese one by the table below.
    //
    // The lookup is an exhaustive `match` on purpose: a new
    // `Lang` variant does not compile until it comes with its
    // wording, so a third language cannot slip past this test.
    let wording = |lang: Lang| -> (&'static str, &'static str, &'static str) {
        match lang {
            Lang::En => ("5s ago", "1d ago", "in the future"),
            Lang::ZhCn => ("5 秒前", "1 天前", "时间在未来"),
        }
    };
    for lang in Lang::ALL {
        let (seconds, days, future) = wording(lang);
        assert_eq!(
            relative_time(now - Duration::seconds(5), now, lang),
            seconds
        );
        assert_eq!(relative_time(now - Duration::hours(24), now, lang), days);
        assert_eq!(
            relative_time(now + Duration::seconds(10), now, lang),
            future
        );
    }
}

// ─── The dashboard shell ─────────────────────────────────────────────────────

/// The top bar's markup.
fn app_bar(html: &str) -> &str {
    let start = html
        .find("<header")
        .unwrap_or_else(|| panic!("the page carries the top bar"));
    let rest = &html[start..];
    let end = rest
        .find("</header>")
        .unwrap_or_else(|| panic!("the top bar is closed"))
        + "</header>".len();
    &rest[..end]
}

/// The sidebar — the desktop navigation and the mobile drawer are
/// the same panel.
fn sidebar(html: &str) -> &str {
    let start = html
        .find("<aside")
        .unwrap_or_else(|| panic!("the page carries the sidebar"));
    let rest = &html[start..];
    let end = rest
        .find("</aside>")
        .unwrap_or_else(|| panic!("the sidebar is closed"))
        + "</aside>".len();
    &rest[..end]
}

/// The sidebar's destination list.
fn sidebar_nav(html: &str) -> &str {
    let bar = sidebar(html);
    let start = bar
        .find("<nav")
        .unwrap_or_else(|| panic!("the sidebar carries the destinations"));
    let rest = &bar[start..];
    let end = rest
        .find("</nav>")
        .unwrap_or_else(|| panic!("the destination list is closed"))
        + "</nav>".len();
    &rest[..end]
}

/// The menu toggle — the top bar's first button that is not a form's
/// submit button.
///
/// The account menu's sign-out button is inside a form; the toggle is
/// not. The lookup does not go by a marker, so the test also sees the
/// bar of an older build.
fn menu_toggle(bar: &str) -> &str {
    let mut forms = 0usize;
    let mut rest = bar;
    while let Some(start) = rest.find('<') {
        let after = &rest[start..];
        let end = after
            .find('>')
            .unwrap_or_else(|| panic!("the tag is closed"))
            + 1;
        let tag = &after[..end];
        if tag.starts_with("<form") {
            forms += 1;
        } else if tag.starts_with("</form") {
            forms = forms.saturating_sub(1);
        } else if tag.starts_with("<button") && forms == 0 {
            return tag;
        }
        rest = &after[end..];
    }
    panic!("the top bar carries the menu button")
}

/// Every anchor of a region: its href and its whole tag.
fn anchors(region: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = region;
    while let Some(start) = rest.find("<a ") {
        let after = &rest[start..];
        let end = after
            .find("</a>")
            .unwrap_or_else(|| panic!("the anchor is closed"))
            + "</a>".len();
        let tag = &after[..end];
        out.push((attribute(tag, "href"), tag.to_string()));
        rest = &after[end..];
    }
    out
}

/// The value of one attribute of a tag.
fn attribute(tag: &str, name: &str) -> String {
    let needle = format!("{name}=\"");
    let start = tag
        .find(&needle)
        .unwrap_or_else(|| panic!("the tag carries {name}"))
        + needle.len();
    let end = start
        + tag[start..]
            .find('"')
            .unwrap_or_else(|| panic!("the {name} attribute is closed"));
    tag[start..end].to_string()
}

/// The value of one attribute of a tag, or an empty string when the
/// tag does not carry it.
fn optional_attribute(tag: &str, name: &str) -> String {
    let needle = format!("{name}=\"");
    let Some(at) = tag.find(&needle) else {
        return String::new();
    };
    let start = at + needle.len();
    let end = start + tag[start..].find('"').unwrap_or(0);
    tag[start..end].to_string()
}

/// The language entries of a page: the buttons of the forms that
/// post to `/lang/{code}`.
fn language_entries(html: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(start) = rest.find("<form") {
        let after = &rest[start..];
        let end = after
            .find("</form>")
            .unwrap_or_else(|| panic!("the form is closed"))
            + "</form>".len();
        let form = &after[..end];
        if form.contains("/lang/") {
            let button_at = form
                .find("<button")
                .unwrap_or_else(|| panic!("the language form has a button"));
            let button = &form[button_at..];
            let tag = &button[..button.find('>').expect("the button is closed") + 1];
            out.push((attribute(form, "action"), tag.to_string()));
        }
        rest = &after[end..];
    }
    out
}

/// The shared language list is legible in the container it is placed in
/// — the sidebar's account panel.
///
/// The entries carry a light and a dark colour each: the panel they sit
/// in follows the theme, so a colour that only works on the dark one
/// would be white-on-white on the light one.
#[test]
fn the_language_list_follows_the_theme() {
    let page = CertsNewTemplate {
        error: None,
        active_nav: "certs",
        lang: Lang::En,
    }
    .render()
    .expect("the page renders");
    let rail = sidebar(&page);

    let entries = language_entries(rail);
    assert!(
        !entries.is_empty(),
        "the account panel carries no language entry: {rail}"
    );
    for (action, tag) in entries {
        let class = attribute(&tag, "class");
        assert!(
            class.contains("text-slate-"),
            "the language entry {action} has no colour: {class}"
        );
        assert!(
            class.contains("dark:text-"),
            "the language entry {action} does not follow the theme: {class}"
        );
    }
}

/// The dashboard shell's contract.
///
/// The sidebar is the only navigation the operator has, so its shape
/// is pinned here: the destinations are written once, every group is
/// reachable, no label wraps, the active entry is marked for a screen
/// reader, and the menu button says what it controls.
#[test]
fn the_sidebar_keeps_its_contract() {
    let html = CertsNewTemplate {
        error: None,
        active_nav: "certs",
        lang: Lang::En,
    }
    .render()
    .expect("the page renders");

    assert_eq!(
        html.matches("<aside").count(),
        1,
        "the destinations must live in one sidebar: {html}"
    );

    let panel = sidebar(&html);
    assert!(
        panel.contains("data-nav-panel"),
        "the sidebar is not marked as the drawer: {panel}"
    );
    assert!(
        panel.contains("id=\"nav-drawer\""),
        "the drawer has no id: {panel}"
    );

    let nav = sidebar_nav(&html);
    for href in [
        "/",
        "/sites",
        "/domains",
        "/tun",
        "/certs",
        "/dns",
        "/traffic",
        "/ratelimit",
        "/logs",
        "/logs/bots",
        "/logs/referers",
        "/logs/tun",
        "/settings",
    ] {
        assert!(
            nav.contains(&format!("href=\"{href}\"")),
            "the sidebar does not reach {href}: {nav}"
        );
    }
    for label in ["Resources", "Observability", "System"] {
        assert!(
            nav.contains(label),
            "the sidebar does not name the {label} group: {nav}"
        );
    }

    // No label wraps: every anchor of the list is nowrap, so a long
    // label stays on one line.
    for (href, tag) in anchors(nav) {
        let class = attribute(&tag, "class");
        assert!(
            class.contains("whitespace-nowrap"),
            "the nav anchor {href} wraps: {class}"
        );
        assert!(
            class.contains("py-3"),
            "the nav anchor {href} is not a touch target: {class}"
        );
    }

    // The active entry is marked for a screen reader, and only it.
    let current: Vec<String> = anchors(nav)
        .into_iter()
        .filter(|(_, tag)| tag.contains("aria-current=\"page\""))
        .map(|(href, _)| href)
        .collect();
    assert_eq!(
        current,
        vec!["/certs".to_string()],
        "the current entry is marked: {nav}"
    );

    // The menu button says what it controls, and it starts closed.
    let bar = app_bar(&html);
    let button = menu_toggle(bar);
    assert_eq!(
        optional_attribute(button, "aria-expanded"),
        "false",
        "the menu button starts closed: {button}"
    );
    assert_eq!(
        optional_attribute(button, "aria-controls"),
        "nav-drawer",
        "the menu button does not name the drawer: {button}"
    );
    assert!(
        html.contains("data-nav-backdrop"),
        "the overlay drawer has no backdrop: {html}"
    );
}

/// Every destination marks itself as the current page — and only
/// itself.
///
/// The four log pages are ordinary sidebar entries, so each one marks
/// its own href.
#[test]
fn the_current_destination_is_the_only_one_marked() {
    for (active_nav, path) in [
        ("dashboard", "/"),
        ("sites", "/sites"),
        ("domains", "/domains"),
        ("tun", "/tun"),
        ("certs", "/certs"),
        ("dns", "/dns"),
        ("traffic", "/traffic"),
        ("ratelimit", "/ratelimit"),
        ("logs", "/logs"),
        ("logs-bots", "/logs/bots"),
        ("logs-referers", "/logs/referers"),
        ("logs-tun", "/logs/tun"),
        ("settings", "/settings"),
    ] {
        let html = CertsNewTemplate {
            error: None,
            active_nav,
            lang: Lang::En,
        }
        .render()
        .expect("the page renders");
        let nav = sidebar_nav(&html);

        let current: Vec<String> = anchors(nav)
            .into_iter()
            .filter(|(_, tag)| tag.contains("aria-current=\"page\""))
            .map(|(href, _)| href)
            .collect();
        assert_eq!(
            current,
            vec![path.to_string()],
            "the {active_nav} page marks the current entry: {nav}"
        );
    }
}

/// The log pages are named by their own title keys, in the operator's
/// language.
#[test]
fn the_sidebar_names_the_log_pages_in_every_language() {
    let english = CertsNewTemplate {
        error: None,
        active_nav: "logs",
        lang: Lang::En,
    }
    .render()
    .expect("the page renders");
    let chinese = CertsNewTemplate {
        error: None,
        active_nav: "logs",
        lang: Lang::ZhCn,
    }
    .render()
    .expect("the page renders");

    for (html, titles) in [
        (
            &english,
            ["Access logs", "Bot logs", "Referral logs", "Tunnel logs"],
        ),
        (&chinese, ["访问日志", "爬虫日志", "来源日志", "隧道日志"]),
    ] {
        let nav = sidebar_nav(html);
        for title in titles {
            assert!(
                nav.contains(&format!(">{title}</span>")) || nav.contains(&format!(">{title}</a>")),
                "the sidebar does not name {title}: {nav}"
            );
        }
    }
}

/// The sidebar holds one account menu, and its panel holds the
/// language list and the sign-out form.
///
/// The sign-out is a POST that carries the CSRF token, and it keeps
/// the red styling.
#[test]
fn the_account_menu_holds_the_language_list_and_the_sign_out() {
    let html = CertsNewTemplate {
        error: None,
        active_nav: "certs",
        lang: Lang::En,
    }
    .render()
    .expect("the page renders");
    let rail = sidebar(&html);

    let logout = rail
        .find("action=\"/logout\"")
        .unwrap_or_else(|| panic!("the sidebar holds the sign-out form"));
    let start = rail[..logout]
        .rfind("<details")
        .unwrap_or_else(|| panic!("the sidebar holds the account menu"));
    let end = rail[start..]
        .find("</details>")
        .unwrap_or_else(|| panic!("the account menu is closed"))
        + "</details>".len();
    let menu = &rail[start..start + end];

    // The sign-out: a POST to /logout, carrying the CSRF token.
    assert!(
        menu.contains("action=\"/logout\""),
        "the account menu has no sign-out form: {menu}"
    );
    assert!(
        menu.contains("name=\"_csrf\""),
        "the sign-out form carries no CSRF token: {menu}"
    );

    // One language entry per available language. The list is computed
    // from the catalog, not hard-coded: the day a third catalog has
    // text in it, this test follows. The menu only offers a choice
    // when there is one — the template's own `>= 2` gate.
    let available = Lang::available();
    if available.len() >= 2 {
        for lang in available {
            assert!(
                menu.contains(&format!("action=\"/lang/{}\"", lang.code())),
                "the account menu does not offer {}: {menu}",
                lang.code()
            );
        }
    } else {
        assert!(
            !menu.contains("/lang/"),
            "the account menu offers a one-item dropdown: {menu}"
        );
    }

    // The sign-out keeps the red styling.
    let logout_at = menu
        .find("action=\"/logout\"")
        .unwrap_or_else(|| panic!("the menu holds the sign-out form"));
    let button_at = menu[logout_at..]
        .find("<button")
        .unwrap_or_else(|| panic!("the sign-out form has a button"))
        + logout_at;
    let button = &menu[button_at..];
    let class = attribute(
        &button[..button.find('>').expect("the button is closed")],
        "class",
    );
    assert!(
        class.contains("text-red-400") && class.contains("hover:text-red-300"),
        "the sign-out lost its styling: {class}"
    );
}

/// The collapsed rail must not clip the account panel.
///
/// The panel is wider than the icon rail. `overflow: hidden` on the
/// sidebar cut the language list and the sign-out off at the rail's
/// edge, so the operator could not read them.
#[test]
fn the_collapsed_rail_does_not_clip_the_account_menu() {
    let html = CertsNewTemplate {
        error: None,
        active_nav: "certs",
        lang: Lang::En,
    }
    .render()
    .expect("the page renders");
    let drawer = sidebar(&html);
    let aside_tag = &drawer[..drawer.find('>').expect("the sidebar tag is closed")];
    let class = attribute(aside_tag, "class");
    let classes: Vec<&str> = class.split_whitespace().collect();
    assert!(
        !classes.contains(&"lg:overflow-hidden"),
        "the collapsed rail still clips the account panel: {classes:?}"
    );
    assert!(
        classes.contains(&"lg:overflow-visible"),
        "the account panel cannot open past the collapsed rail: {classes:?}"
    );
    let logout = drawer
        .find("action=\"/logout\"")
        .expect("the sidebar holds the sign-out form");
    let menu_at = drawer[..logout]
        .rfind("<details")
        .expect("the sidebar holds the account menu");
    let panel = &drawer[menu_at..];
    assert!(
        panel.contains("w-56") && panel.contains("absolute"),
        "the account panel is no longer the floating menu: {panel}"
    );
}

/// Only the section of the current page opens with the page.
///
/// Several open sections made the destination list tall enough to
/// scroll. One open section keeps the list short.
#[test]
fn only_the_section_of_the_current_page_opens() {
    let certs = CertsNewTemplate {
        error: None,
        active_nav: "certs",
        lang: Lang::En,
    }
    .render()
    .expect("the page renders");
    let nav = sidebar_nav(&certs);
    let sections: Vec<&str> = nav.split("<details data-nav-section").skip(1).collect();
    assert_eq!(
        sections.len(),
        3,
        "the sidebar does not fold its three sections: {nav}"
    );
    assert!(
        sections[0].starts_with(" class=\"group\" open"),
        "the resources section stays closed on the certificates page: {}",
        sections[0]
    );
    assert!(
        !sections[1].contains(" open"),
        "observability opens beside resources: {}",
        sections[1]
    );
    assert!(
        !sections[2].contains(" open"),
        "system opens beside resources: {}",
        sections[2]
    );

    let overview = CertsNewTemplate {
        error: None,
        active_nav: "dashboard",
        lang: Lang::En,
    }
    .render()
    .expect("the page renders");
    let overview_nav = sidebar_nav(&overview);
    assert!(
        !overview_nav.contains("data-nav-section class=\"group\" open"),
        "a section opens on Overview: {overview_nav}"
    );
}

/// The sidebar stays in the viewport: the brand and the account menu
/// are pinned, and only the destination list scrolls when it does not
/// fit. A rail that scrolled away with the page left a gap under
/// Account.
#[test]
fn the_desktop_sidebar_stays_pinned_and_only_the_list_scrolls() {
    let html = CertsNewTemplate {
        error: None,
        active_nav: "certs",
        lang: Lang::En,
    }
    .render()
    .expect("the page renders");
    let drawer = sidebar(&html);

    for (href, tag) in anchors(sidebar_nav(&html)) {
        let class = attribute(&tag, "class");
        assert!(
            class.contains("py-3") && class.contains("lg:py-2"),
            "the drawer row {href} lost its touch target or its desktop height: {class}"
        );
    }
    let aside_tag = &drawer[..drawer.find('>').expect("the sidebar tag is closed")];
    let class = attribute(aside_tag, "class");
    let classes: Vec<&str> = class.split_whitespace().collect();
    let nav_tag_end = drawer
        .find("<nav")
        .expect("the sidebar carries the destinations");
    let nav_open = &drawer[nav_tag_end..drawer[nav_tag_end..].find('>').unwrap() + nav_tag_end];
    assert!(
        classes.contains(&"h-screen")
            && classes.contains(&"lg:sticky")
            && classes.contains(&"lg:overflow-visible"),
        "the desktop sidebar does not stay pinned to the viewport: {classes:?}"
    );
    assert!(
        !classes.contains(&"lg:relative"),
        "the desktop sidebar still leaves the viewport on scroll: {classes:?}"
    );
    assert!(
        nav_open.contains("overflow-y-auto") && nav_open.contains("min-h-0"),
        "the destination list cannot scroll inside the pinned rail: {nav_open}"
    );
    assert!(
        html.contains("data-nav-collapse") && !html.contains("syncNavStick"),
        "the sidebar still drops its pin when the list is tall: {html}"
    );
}

/// The collapse control sits on the vertical divider, centered in the
/// viewport, so it stays reachable while the page scrolls.
#[test]
fn the_collapse_control_sits_on_the_sidebar_divider() {
    let html = CertsNewTemplate {
        error: None,
        active_nav: "certs",
        lang: Lang::En,
    }
    .render()
    .expect("the page renders");
    let start = html
        .find("<button type=\"button\" data-nav-collapse")
        .expect("the page carries the collapse control");
    let end = html[start..]
        .find('>')
        .map(|i| start + i)
        .unwrap_or(html.len());
    let tag = &html[start..end];
    let classes = attribute(tag, "class");
    assert!(
        classes.contains("top-1/2")
            && classes.contains("left-16")
            && classes.contains("-translate-x-1/2"),
        "the collapse control is not on the divider: {classes}"
    );
}

/// An activity row with a long URL must be allowed to shrink, or the
/// Overview stretches past a phone viewport.
///
/// A flex item's default `min-width: auto` is the min-content size of
/// its text. An ACME error that carries a URL with no spaces is one
/// long token, so without `min-w-0` the row — and the page — grow
/// past the screen.
#[test]
fn the_activity_row_can_shrink_beside_a_long_url() {
    let html = DashboardTemplate {
        site_count: 0,
        domain_count: 0,
        online_tun_count: 0,
        total_tun_count: 0,
        cert_count: 0,
        cert_in_flight_count: 0,
        cert_failed_count: 0,
        activity: vec![ActivityRow {
            when: "1s ago".to_string(),
            kind: "ACME".to_string(),
            message: "https://dnspod.tencentcloudapi.com/very/long/path/without/spaces".to_string(),
            is_error: true,
        }],
        traffic_rps: "0.0".to_string(),
        traffic_error_pct: "0.00%".to_string(),
        traffic_active: 0,
        blocked: vec![],
        cache_stats: kyno_core::CacheStats::default(),
        active_nav: "dashboard",
        lang: Lang::En,
    }
    .render()
    .expect("the overview renders");

    assert!(
        html.contains("id=\"dashboard-activity\""),
        "the activity panel is missing: {html}"
    );
    assert!(
        html.contains("min-w-0 flex-1") && html.contains("break-words"),
        "the activity message cannot shrink: {html}"
    );
    assert!(
        html.contains("class=\"min-w-0 w-full px-4"),
        "the overview main cannot shrink: {html}"
    );
    assert!(
        !html.contains("lg:col-span-4"),
        "the activity feed is still a side column: {html}"
    );
    assert!(
        !html.contains("max-w-7xl"),
        "the overview main is still capped: {html}"
    );
}

/// Blocked clients sit above Recent ACME activity.
///
/// The blocked list is the live attack view; the activity feed is
/// the longer log and stays at the bottom of the Overview.
#[test]
fn blocked_clients_sit_above_recent_acme_activity() {
    let html = DashboardTemplate {
        site_count: 0,
        domain_count: 0,
        online_tun_count: 0,
        total_tun_count: 0,
        cert_count: 0,
        cert_in_flight_count: 0,
        cert_failed_count: 0,
        activity: vec![ActivityRow {
            when: "1s ago".to_string(),
            kind: "ACME".to_string(),
            message: "order-created".to_string(),
            is_error: false,
        }],
        traffic_rps: "0.0".to_string(),
        traffic_error_pct: "0.00%".to_string(),
        traffic_active: 0,
        blocked: vec![],
        cache_stats: kyno_core::CacheStats::default(),
        active_nav: "dashboard",
        lang: Lang::En,
    }
    .render()
    .expect("the overview renders");

    let blocked = html
        .find("id=\"dashboard-blocked\"")
        .expect("the blocked-clients panel is on the overview");
    let activity = html
        .find("id=\"dashboard-activity\"")
        .expect("the activity panel is on the overview");
    assert!(
        blocked < activity,
        "Blocked clients must sit above Recent ACME activity: {html}"
    );
}

/// The brand lockup is the mark, KynoFront, and the smaller byline.
#[test]
fn the_brand_lockup_carries_the_kynocdn_byline() {
    let html = CertsNewTemplate {
        error: None,
        active_nav: "certs",
        lang: Lang::En,
    }
    .render()
    .expect("the page renders");
    let rail = sidebar(&html);
    assert!(
        rail.contains("/assets/logo.png"),
        "the sidebar does not show the KynoCDN mark: {rail}"
    );
    assert!(
        rail.contains("width=\"24\" height=\"24\"") && rail.contains("w-6 h-6 max-w-none"),
        "the sidebar mark is not 24 pixels: {rail}"
    );
    assert!(
        rail.contains("by KynoCDN"),
        "the sidebar brand has no byline: {rail}"
    );
    assert!(
        html.contains("data-nav-collapse"),
        "the sidebar has no collapse control: {html}"
    );
    assert!(
        rail.contains("lg:w-16"),
        "the desktop sidebar does not open as an icon rail: {rail}"
    );
    assert!(
        rail.contains("data-nav-label class=\"lg:hidden"),
        "the desktop sidebar still shows its labels by default: {rail}"
    );
    assert!(
        html.contains("kynofront.nav.collapsed"),
        "the sidebar does not restore a stored collapse choice before paint: {html}"
    );
    assert!(
        html.contains("window.__KYNO_FRONT_I18N"),
        "the base layout does not write the dictionary app.js reads: {html}"
    );
    assert!(
        html.contains("href=\"/favicon.ico\""),
        "the page does not name the favicon: {html}"
    );

    let login = LoginTemplate {
        next: "",
        error: "",
        lang: Lang::En,
    }
    .render()
    .expect("the login page renders");
    assert!(
        login.contains("/assets/logo.png") && login.contains("by KynoCDN"),
        "the login page does not carry the brand lockup: {login}"
    );
}

/// The login page carries no language switcher.
///
/// The switcher writes the language cookie, so it needs a session —
/// and the login page is where nobody has one yet (issue #419). The
/// page's language comes from the cookie, then `Accept-Language`, then
/// the default.
#[test]
fn the_login_page_carries_no_language_switcher() {
    let login = LoginTemplate {
        next: "",
        error: "",
        lang: Lang::En,
    }
    .render()
    .expect("the login page renders");

    assert!(
        !login.contains("/lang/"),
        "the login page must not offer the language switcher: {login}"
    );
    assert!(
        !login.contains("data-login-lang"),
        "the login page still has the switcher's corner slot: {login}"
    );
}

/// A site whose backend is a long `file://` URL must truncate inside
/// the mobile card, or the Sites list stretches past a phone viewport.
#[test]
fn the_sites_list_truncates_a_long_backend_on_a_narrow_card() {
    let now = Utc::now();
    let html = SitesTableView {
        sites: vec![Site {
            name: "html".to_string(),
            backend: "file:///Users/geax/code/geax/github.com/yaitoo/proxy/cmd/mux/yaitoo"
                .to_string(),
            enabled: true,
            created_at: now,
            updated_at: now,
            host_mode: HostMode::Passthrough,
            host_custom: None,
            domain_count: 1,
        }],
        active_nav: "sites",
        lang: Lang::En,
    }
    .render()
    .expect("the sites table renders");

    assert!(
        html.contains("min-w-0 truncate max-w-full"),
        "the mobile backend cell cannot shrink: {html}"
    );
}

// ─── The title row (issue #422) ─────────────────────────────────────────────

/// The rendered HTML of every form page, with the page's path and the id
/// of the form its buttons submit.
///
/// The pages carry the data they need to render and nothing else: the
/// assertions below are about the page's shape, not about its content.
fn every_form_page() -> Vec<(&'static str, &'static str, String)> {
    vec![
        ("/sites/new", "sites-form", sites_new()),
        ("/sites/edit", "sites-form", sites_edit()),
        ("/domains/new", "domains-form", domains_new()),
        ("/domains/edit", "domains-form", domains_edit()),
        ("/dns/new", "dns-form", dns_new()),
        ("/dns/edit", "dns-form", dns_edit()),
        ("/tun/new", "tun-form", tun_new()),
        ("/tun/edit", "tun-form", tun_edit()),
        ("/certs/new", "certs-form", certs_new()),
        ("/settings", "settings-gateway-form", settings()),
    ]
}

fn sites_new() -> String {
    SitesNewTemplate {
        site: None,
        action: "create",
        error: None,
        field_error: None,
        active_nav: "sites",
        tunnels: Vec::new(),
        rate_limit: RateLimitPolicy::default(),
        known_bots: Vec::new(),
        rate_limit_bots: Default::default(),
        provider_view: Default::default(),
        providers: Vec::new(),
        active_tab: "basic",
        lang: Lang::En,
    }
    .render()
    .expect("the site form renders")
}

fn sites_edit() -> String {
    SitesEditTemplate {
        site: None,
        action: "update",
        error: None,
        field_error: None,
        active_nav: "sites",
        tunnels: Vec::new(),
        rate_limit: RateLimitPolicy::default(),
        known_bots: Vec::new(),
        rate_limit_bots: Default::default(),
        provider_view: Default::default(),
        providers: Vec::new(),
        active_tab: "basic",
        lang: Lang::En,
    }
    .render()
    .expect("the site form renders")
}

fn domains_new() -> String {
    DomainsNewTemplate {
        sites: Vec::new(),
        dns_providers: Vec::new(),
        error: None,
        active_nav: "domains",
        preselected_site: None,
        preselected_site_name: None,
        return_site: None,
        domain_value: String::new(),
        dns_provider_value: String::new(),
        auto_issue_checked: true,
        edit_domain: None,
        current_auto_issue: false,
        enabled_checked: true,
        challenge_kind_value: String::new(),
        action: "create",
        lang: Lang::En,
    }
    .render()
    .expect("the domain form renders")
}

fn domains_edit() -> String {
    DomainsEditTemplate {
        sites: Vec::new(),
        dns_providers: Vec::new(),
        error: None,
        active_nav: "domains",
        preselected_site: None,
        preselected_site_name: None,
        return_site: None,
        domain_value: String::new(),
        dns_provider_value: String::new(),
        auto_issue_checked: true,
        edit_domain: Some("example.com".to_string()),
        current_auto_issue: false,
        enabled_checked: true,
        challenge_kind_value: String::new(),
        action: "update",
        lang: Lang::En,
    }
    .render()
    .expect("the domain form renders")
}

/// The new-domain form as it is opened from a site's domain page
/// (issue #426): the site is locked and the form carries the source
/// site.
fn domains_new_for_site() -> String {
    DomainsNewTemplate {
        sites: vec![test_site("alpha")],
        dns_providers: Vec::new(),
        error: None,
        active_nav: "domains",
        preselected_site: Some("alpha".to_string()),
        preselected_site_name: Some("alpha".to_string()),
        return_site: Some("alpha".to_string()),
        domain_value: String::new(),
        dns_provider_value: String::new(),
        auto_issue_checked: false,
        edit_domain: None,
        current_auto_issue: false,
        enabled_checked: true,
        challenge_kind_value: String::new(),
        action: "create",
        lang: Lang::En,
    }
    .render()
    .expect("the domain form renders")
}

/// The edit-domain form as it is opened from a site's domain page
/// (issue #426): the domain's own site stays locked, and the form
/// carries the source site.
fn domains_edit_for_site() -> String {
    DomainsEditTemplate {
        sites: vec![test_site("alpha")],
        dns_providers: Vec::new(),
        error: None,
        active_nav: "domains",
        preselected_site: Some("alpha".to_string()),
        preselected_site_name: Some("alpha".to_string()),
        return_site: Some("alpha".to_string()),
        domain_value: "www.example.com".to_string(),
        dns_provider_value: String::new(),
        auto_issue_checked: false,
        edit_domain: Some("www.example.com".to_string()),
        current_auto_issue: false,
        enabled_checked: true,
        challenge_kind_value: String::new(),
        action: "update",
        lang: Lang::En,
    }
    .render()
    .expect("the domain form renders")
}

/// A site of the fixtures.
fn test_site(name: &str) -> Site {
    Site {
        name: name.to_string(),
        backend: "http://127.0.0.1:8080".to_string(),
        enabled: true,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        host_mode: HostMode::Passthrough,
        host_custom: None,
        domain_count: 0,
    }
}

/// A domain of the fixtures.
fn test_domain(domain: &str, site_name: &str) -> Domain {
    Domain {
        domain: domain.to_string(),
        site_name: site_name.to_string(),
        enabled: true,
        auto_issue: false,
        dns_provider: None,
        challenge_kind: None,
        created_at: Utc::now(),
    }
}

/// The site's domain page, with one domain (issue #426).
fn site_domains_page() -> String {
    SiteDomainsTemplate {
        site: test_site("alpha"),
        domains: vec![test_domain("www.example.com", "alpha")],
        sites: vec![test_site("alpha")],
        active_nav: "domains",
        lang: Lang::En,
    }
    .render()
    .expect("the site's domain page renders")
}

/// The site's domain page of a site that has no domain yet.
fn site_domains_page_empty() -> String {
    SiteDomainsTemplate {
        site: test_site("alpha"),
        domains: Vec::new(),
        sites: vec![test_site("alpha")],
        active_nav: "domains",
        lang: Lang::En,
    }
    .render()
    .expect("the site's domain page renders")
}

/// The content column of a page — without the sidebar, so a link of
/// the page's own is not confused with a destination of the shell.
fn main_of(html: &str) -> String {
    let start = html
        .find("<main")
        .unwrap_or_else(|| panic!("the page has a main: {html}"));
    let end = start
        + html[start..]
            .find("</main>")
            .unwrap_or_else(|| panic!("the main is closed: {html}"))
        + "</main>".len();
    html[start..end].to_string()
}

fn dns_new() -> String {
    DnsProvidersNewTemplate {
        provider: None,
        is_edit: false,
        error: None,
        active_nav: "dns",
        cf_token: None,
        cf_token_set: false,
        aliyun_ak_id: None,
        aliyun_ak_secret: None,
        aliyun_ak_secret_set: false,
        aliyun_region: None,
        tencent_secret_id: None,
        tencent_secret_key: None,
        tencent_secret_key_set: false,
        lang: Lang::En,
    }
    .render()
    .expect("the DNS form renders")
}

fn dns_edit() -> String {
    DnsProvidersEditTemplate {
        provider: None,
        is_edit: true,
        error: None,
        active_nav: "dns",
        cf_token: None,
        cf_token_set: false,
        aliyun_ak_id: None,
        aliyun_ak_secret: None,
        aliyun_ak_secret_set: false,
        aliyun_region: None,
        tencent_secret_id: None,
        tencent_secret_key: None,
        tencent_secret_key_set: false,
        lang: Lang::En,
    }
    .render()
    .expect("the DNS form renders")
}

fn tun_new() -> String {
    TunnelsNewTemplate {
        tun: None,
        action: "create",
        error: None,
        active_nav: "tun",
        lang: Lang::En,
    }
    .render()
    .expect("the tunnel form renders")
}

fn tun_edit() -> String {
    TunnelsEditTemplate {
        tun: None,
        action: "update",
        error: None,
        active_nav: "tun",
        lang: Lang::En,
    }
    .render()
    .expect("the tunnel form renders")
}

fn certs_new() -> String {
    CertsNewTemplate {
        error: None,
        active_nav: "certs",
        lang: Lang::En,
    }
    .render()
    .expect("the certificate form renders")
}

fn settings() -> String {
    SettingsTemplate {
        provider: "",
        providers: Vec::new(),
        kyno_headers_enabled: true,
        client_ip_header: "",
        client_country_header: "",
        client_region_header: "",
        origin_guard_enabled: false,
        provider_ranges: Vec::new(),
        guard_rejections: 0,
        updated_at: String::new(),
        revision: 0,
        synced_revision: 0,
        logs_error: None,
        log_retention: LogRetentionView {
            access_retention_days: 0,
            bot_retention_days: 0,
            referer_retention_days: 0,
            process_retention_days: 0,
            cleanup_interval_secs: 0,
            max_retention_days: 0,
            dirs: LogDirsView {
                access: String::new(),
                bot: String::new(),
                referer: String::new(),
            },
            process_path: None,
        },
        badbots: BadbotsSettingsView {
            enabled: false,
            evidence_policy: "strict",
            abuseipdb_api_key: None,
            crowdsec_api_key: None,
            updated_at: String::new(),
            revision: 0,
            synced_revision: 0,
        },
        dashboard: ConsoleApiView {
            node_id: String::new(),
            console_api: String::new(),
            node_key: Secret::new(String::new()),
            has_node_key: false,
            access_token: Secret::new(String::new()),
            can_rotate: false,
            console_enabled: false,
            plaintext_remote: false,
            notice: None,
        },
        console_status: ConsoleStatusView {
            state: ChannelState::Offline,
            last_handshake_at: String::new(),
            last_error: String::new(),
            configured: false,
        },
        active_tab: "gateway",
        error: None,
        badbots_error: None,
        dashboard_error: None,
        active_nav: "settings",
        lang: Lang::En,
    }
    .render()
    .expect("the settings page renders")
}

/// Is the attribute name that ends at `end` followed by a boundary?
///
/// The attribute name ends at the whitespace (or the quote) that follows
/// it, so `data-form-toolbar` does not match `data-form-toolbar-actions`.
fn hook_boundary(html: &str, end: usize) -> bool {
    html[end..]
        .chars()
        .next()
        .map(|c| c.is_whitespace() || c == '"' || c == '\'' || c == '>')
        .unwrap_or(true)
}

/// Where the attribute `name` starts on the page, if the page carries it.
///
/// The search is boundary-aware, so `data-form-header` never matches
/// `data-form-header-nav`.
fn find_hook(html: &str, name: &str) -> Option<usize> {
    let mut at = 0usize;
    while let Some(found) = html[at..].find(name) {
        let start = at + found;
        let end = start + name.len();
        if hook_boundary(html, end) {
            return Some(start);
        }
        at = end;
    }
    None
}

/// How many elements carry the attribute `name`.
fn count_hooks(html: &str, name: &str) -> usize {
    let mut count = 0usize;
    let mut at = 0usize;
    while let Some(found) = html[at..].find(name) {
        let start = at + found;
        let end = start + name.len();
        if hook_boundary(html, end) {
            count += 1;
        }
        at = end;
    }
    count
}

/// Does the markup carry the class `name`?
///
/// The class has to be a whole token: `border-b` is not the same class
/// as `border-b-2`, and a plain substring search would not tell them
/// apart.
fn has_class(html: &str, name: &str) -> bool {
    let mut at = 0usize;
    while let Some(found) = html[at..].find(name) {
        let start = at + found;
        let end = start + name.len();
        let before = html[..start]
            .chars()
            .next_back()
            .map(|c| c.is_whitespace() || c == '"' || c == '\'')
            .unwrap_or(true);
        let after = html[end..]
            .chars()
            .next()
            .map(|c| c.is_whitespace() || c == '"' || c == '\'')
            .unwrap_or(true);
        if before && after {
            return true;
        }
        at = end;
    }
    false
}

/// The element that carries `marker`, with everything inside it, and
/// where that element starts on the page.
///
/// The marker is found with the same boundary rule as `count_hooks`,
/// so a prefix never matches a longer attribute name. The element is
/// a `<div>`, so its closing tag is found by counting the nested
/// `<div>` openings.
fn region_of(html: &str, marker: &str) -> (usize, String) {
    let at = find_hook(html, marker).unwrap_or_else(|| panic!("the page carries {marker}"));
    let open = html[..at].rfind('<').unwrap_or(0);
    let rest = &html[open..];
    assert!(
        rest.starts_with("<div"),
        "the element that carries {marker} is not a <div>: {rest}"
    );
    let mut depth = 0usize;
    let mut index = 0usize;
    while let Some(next) = rest[index..].find('<') {
        let tag_at = index + next;
        let tag_end = rest[tag_at..]
            .find('>')
            .unwrap_or_else(|| panic!("the tag is closed"))
            + tag_at
            + 1;
        let tag = &rest[tag_at..tag_end];
        if tag.starts_with("<div") {
            depth += 1;
        } else if tag.starts_with("</div") {
            depth -= 1;
            if depth == 0 {
                return (open, rest[..tag_end].to_string());
            }
        }
        index = tag_end;
    }
    panic!("the element that carries {marker} is closed")
}

/// The page's HTML without its `<noscript>` fallback block.
///
/// The block names the tab hooks in its CSS rules, so a search for
/// `data-tab-strip` in the raw HTML finds the rule, not the element.
fn without_noscript(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find("<noscript>") {
        out.push_str(&rest[..start]);
        let Some(end) = rest[start..].find("</noscript>") else {
            return out;
        };
        rest = &rest[start + end + "</noscript>".len()..];
    }
    out.push_str(rest);
    out
}

/// Every form page opens with one **title row**: the heading and the
/// form's buttons on one line.
///
/// The row replaced a title block above a row of buttons, and the two
/// could not share a line: the operator's eye had to cross the whole
/// page to find the save button.
#[test]
fn the_form_pages_put_their_title_and_their_buttons_on_one_row() {
    for (path, form_id, html) in every_form_page() {
        let page = without_noscript(&html);
        assert_eq!(
            count_hooks(&page, "data-form-toolbar"),
            1,
            "{path} must render exactly one title row: {page}"
        );
        let (toolbar_at, toolbar) = region_of(&page, "data-form-toolbar");
        // The row is the list pages' toolbar recipe: one column on a
        // narrow viewport, two on a wide one.
        for class in [
            "mt-2",
            "mb-6",
            "flex",
            "flex-col",
            "sm:flex-row",
            "sm:items-center",
            "sm:justify-between",
            "gap-4",
        ] {
            assert!(
                toolbar.contains(class),
                "the title row of {path} lost the {class} class: {toolbar}"
            );
        }
        // The heading and the buttons are both inside the row, and the
        // heading comes first.
        let heading_at = toolbar
            .find("<h1")
            .expect("the title row carries a heading");
        let actions_at = toolbar
            .find("data-form-toolbar-actions")
            .expect("the title row carries the buttons");
        assert!(
            heading_at < actions_at,
            "the heading of {path} must come before its buttons: {toolbar}"
        );
        // The heading is the list pages' heading.
        assert!(
            toolbar.contains("text-2xl md:text-3xl font-bold text-slate-900 dark:text-white"),
            "the heading of {path} lost the list-page recipe: {toolbar}"
        );
        assert!(
            toolbar.contains("text-slate-600 dark:text-slate-300 text-sm md:text-base mt-1"),
            "the subtitle of {path} lost the list-page recipe: {toolbar}"
        );
        // The row sits **outside** the form: the heading is a page
        // heading and the buttons are not inside the form. The page's
        // own form has to start after the row ends — a row nested
        // inside a form would put the form's own tag before it.
        // (The layout carries a logout form of its own, so the page's
        // form is found by its id, not by the first `<form`.)
        let id_at = page
            .find(&format!("id=\"{form_id}\""))
            .expect("the page names its form");
        let first_form_at = page[..id_at]
            .rfind("<form")
            .expect("the id sits on the form's own tag");
        assert!(
            toolbar_at + toolbar.len() <= first_form_at,
            "the title row of {path} must sit outside its form: {page}"
        );
    }
}

/// The title row's buttons are the list pages' buttons.
///
/// The form's action reads as a page control: the same primary button
/// the list pages use, with the cancel link beside it.
#[test]
fn the_form_toolbar_buttons_match_the_list_page() {
    for (path, _, html) in every_form_page() {
        let page = without_noscript(&html);
        let (_, actions) = region_of(&page, "data-form-toolbar-actions");
        assert!(
            actions.contains("py-2.5") && actions.contains("shadow-sm"),
            "the {path} buttons are not the list-page primary: {actions}"
        );
        assert!(
            !actions.contains("h-8"),
            "the {path} buttons still use the compact button: {actions}"
        );
    }
}

/// The pages that carry a cancel link use the secondary button, and the
/// primary button is the rightmost control.
///
/// The settings page has no cancel link: its save key submits the open
/// panel, and the panel is left with the page.
#[test]
fn the_form_toolbar_cancel_is_the_secondary_button() {
    for (path, _, html) in every_form_page() {
        if path == "/settings" {
            continue;
        }
        let page = without_noscript(&html);
        let (_, actions) = region_of(&page, "data-form-toolbar-actions");
        assert!(
            actions.contains("rounded-lg border"),
            "the {path} cancel link is not the secondary button: {actions}"
        );
        // The primary button is the rightmost control: the cancel link
        // sits to its left.
        let cancel_at = actions
            .find("<a ")
            .expect("the buttons carry a cancel link");
        let submit_at = actions
            .find("type=\"submit\"")
            .expect("the buttons carry a submit button");
        assert!(
            cancel_at < submit_at,
            "the {path} cancel link must sit left of the submit button: {actions}"
        );
    }
}

/// The submit button is tied to its form with the HTML5 `form` attribute.
///
/// The title row lives outside the `<form>`, so the button cannot be a
/// descendant of the form any more: the attribute is what makes the
/// button submit that form — and it is what keeps the implicit
/// submission (the Enter key in a field) working.
#[test]
fn the_form_pages_tie_their_submit_button_to_their_form() {
    for (path, form_id, html) in every_form_page() {
        let page = without_noscript(&html);
        assert!(
            page.contains(&format!("id=\"{form_id}\"")),
            "{path} must name its form {form_id}: {page}"
        );
        assert!(
            page.contains(&format!("form=\"{form_id}\"")),
            "{path} must tie its submit button to {form_id}: {page}"
        );
        // The button sits outside the form it submits.
        let button_at = page
            .find(&format!("form=\"{form_id}\""))
            .expect("the page ties a button to its form");
        let form_at = page
            .find(&format!("id=\"{form_id}\""))
            .expect("the page names its form");
        assert!(
            button_at < form_at,
            "the submit button of {path} must sit outside its form: {page}"
        );
    }
}

/// The pages without a page-level navigation carry no sticky bar.
///
/// A bar with nothing in it but a rule is a second divider above the
/// form card; the four short forms carry their buttons in the title row
/// and need no navigation at all.
#[test]
fn the_pages_without_navigation_carry_no_form_header() {
    for (path, _, html) in every_form_page() {
        let page = without_noscript(&html);
        let has_navigation = matches!(path, "/sites/new" | "/sites/edit" | "/settings");
        if has_navigation {
            assert_eq!(
                count_hooks(&page, "data-form-header"),
                1,
                "{path} must carry its sticky navigation bar: {page}"
            );
            assert_eq!(
                count_hooks(&page, "data-form-header-nav"),
                1,
                "{path} must carry its navigation slot: {page}"
            );
            // The bar carries the navigation only — the buttons moved to
            // the title row.
            let (_, bar) = region_of(&page, "data-form-header");
            assert!(
                !bar.contains("data-form-header-actions"),
                "the sticky bar of {path} still carries the buttons: {bar}"
            );
            assert!(
                !bar.contains("type=\"submit\""),
                "the sticky bar of {path} still carries a submit button: {bar}"
            );
            // The navigation slot's bottom border is the rule under the
            // tabs. A second border on the strip itself would draw a
            // line inside the bar.
            let (_, nav) = region_of(&page, "data-form-header-nav");
            assert!(
                has_class(&nav, "border-b"),
                "the navigation slot of {path} lost the rule under the tabs: {nav}"
            );
            if find_hook(&page, "data-tab-strip").is_some() {
                let (_, strip) = region_of(&page, "data-tab-strip");
                assert!(
                    !has_class(&strip, "border-b"),
                    "the tab strip of {path} draws a second rule inside the bar: {strip}"
                );
                // The buttons sit above the tabs: the title row is
                // outside the form and the tab strip is inside it.
                let buttons_at = find_hook(&page, "data-form-toolbar-actions")
                    .expect("the page carries the title row's buttons");
                let tabs_at =
                    find_hook(&page, "data-tab-strip").expect("the page carries the tab strip");
                assert!(
                    buttons_at < tabs_at,
                    "the buttons of {path} must sit above the tabs: {page}"
                );
            }
        } else {
            assert_eq!(
                count_hooks(&page, "data-form-header"),
                0,
                "{path} must not draw a sticky bar: {page}"
            );
            assert_eq!(
                count_hooks(&page, "data-form-header-nav"),
                0,
                "{path} must not draw an empty navigation slot: {page}"
            );
        }
    }
}

/// The form pages keep the ids their navigation names.
#[test]
fn the_form_pages_keep_their_heading_ids() {
    for (path, _, html) in every_form_page() {
        let page = without_noscript(&html);
        let expected = match path {
            "/sites/new" | "/sites/edit" => Some("site-form-title"),
            "/domains/new" | "/domains/edit" => Some("domain-form-title"),
            "/dns/new" | "/dns/edit" => Some("dns-form-title"),
            _ => None,
        };
        let Some(expected) = expected else {
            continue;
        };
        assert!(
            page.contains(&format!("id=\"{expected}\"")),
            "the heading of {path} lost the id {expected}: {page}"
        );
    }
    // The site form's tab strip names the heading of the title row.
    let site = sites_new();
    assert!(
        site.contains("aria-labelledby=\"site-form-title\""),
        "the tab strip lost the heading it names: {site}"
    );
}

// ─── The site's domain page (issue #426) ───────────────────────────────────

/// The not-found page is a whole page, not a bare fragment.
///
/// The 404 of the admin UI used to be a `<div>` — the operator who
/// mistyped a URL got a line of text and nothing else. The page is the
/// admin UI's own now: the shell, the title and the message (issue
/// #426).
#[test]
fn the_not_found_page_is_a_whole_page() {
    let html = NotFoundTemplate {
        message: "Site not found".to_string(),
        active_nav: "",
        lang: Lang::En,
    }
    .render()
    .expect("the not-found page renders");

    assert!(
        html.contains("<html"),
        "the not-found page must be a whole page: {html}"
    );
    assert!(
        html.contains("Site not found"),
        "the not-found page must carry its message: {html}"
    );
}

/// The settings views hold their credentials in cleartext, so they must
/// not print them.
///
/// The credentials are wrapped in [`Secret`]: the view can be logged,
/// and the log carries a placeholder instead of the key. The views
/// carry no `Debug` impl of their own — the type does the redacting.
#[test]
fn the_settings_views_do_not_print_their_credentials() {
    let reputation = BadbotsSettingsView {
        enabled: true,
        evidence_policy: "strict",
        abuseipdb_api_key: Some(Secret::new("the-abuseipdb-key")),
        crowdsec_api_key: Some(Secret::new("the-crowdsec-key")),
        updated_at: String::new(),
        revision: 0,
        synced_revision: 0,
    };
    let printed = format!("{reputation:?}");
    assert!(!printed.contains("the-abuseipdb-key"), "{printed}");
    assert!(!printed.contains("the-crowdsec-key"), "{printed}");

    let console = ConsoleApiView {
        node_id: String::new(),
        console_api: String::new(),
        node_key: Secret::new("the-operator-node-key"),
        has_node_key: true,
        access_token: Secret::new("the-operator-access-token"),
        can_rotate: true,
        console_enabled: true,
        plaintext_remote: false,
        notice: None,
    };
    let printed = format!("{console:?}");
    assert!(!printed.contains("the-operator-node-key"), "{printed}");
    assert!(!printed.contains("the-operator-access-token"), "{printed}");
}

/// The site's domain page paints no overlay and no dialog.
///
/// The closed `<dialog>` of the page was laid out as a full-width flex
/// container: the Tailwind `flex` utility is an author-origin
/// declaration and beats the browser's own UA-origin hiding rule, so the
/// translucent backdrop lay over the table (issue #426).
#[test]
fn the_site_domain_page_paints_no_dialog() {
    let html = site_domains_page();

    assert!(
        !html.contains("<dialog"),
        "the page must not render a dialog: {html}"
    );
    assert!(
        !html.contains("bg-black/50"),
        "the page must not paint a backdrop: {html}"
    );
}

/// The site's domain page links to the scoped new-domain form, and
/// every row carries the actions of the global list.
#[test]
fn the_site_domain_page_offers_the_scoped_new_domain_form() {
    let html = site_domains_page();

    // The New domain action is a link to the standard form page.
    assert!(
        html.contains(r#"href="/domains/new?site=alpha""#),
        "the New domain action must open the scoped form: {html}"
    );
    assert!(
        html.contains("New domain"),
        "the New domain action must carry its label: {html}"
    );

    // Every row can be edited.
    assert!(
        html.contains(r#"aria-label="Edit www.example.com""#),
        "the Edit link must name its domain: {html}"
    );

    // The delete button removes the row — the table row on a desktop
    // viewport, the card on a narrow one.
    assert!(
        html.contains(r#"hx-target="closest tr""#),
        "the delete button must remove the row: {html}"
    );
    assert!(
        html.contains(r#"hx-target="closest .p-4""#),
        "the delete button must remove the card: {html}"
    );
    assert!(
        html.contains(r#"hx-swap="delete""#),
        "the delete button must swap the target away: {html}"
    );
}

/// The site's Edit link carries the source site.
///
/// Without the parameter the edit form has no source site: its back
/// link, its Cancel button and the redirect after a save all leave for
/// the global list instead of the site's own (issue #426).
#[test]
fn the_site_domain_page_links_to_the_scoped_edit_form() {
    let html = site_domains_page();

    assert!(
        html.contains(r#"href="/domains/www.example.com/edit?site=alpha""#),
        "the Edit link must carry the source site: {html}"
    );
}

/// The empty site domain page points at the scoped form as well.
#[test]
fn the_empty_site_domain_page_offers_the_scoped_new_domain_form() {
    let html = site_domains_page_empty();

    assert!(
        html.contains(r#"href="/domains/new?site=alpha""#),
        "the empty state must link to the scoped form: {html}"
    );
}

/// The new-domain form of a site is scoped to that site, and every exit
/// path returns there.
#[test]
fn the_new_domain_form_scoped_to_a_site_returns_to_that_site() {
    let html = domains_new_for_site();
    let main = main_of(&html);

    // The site is locked: the name is shown as text and posted in a
    // hidden field, and there is no dropdown.
    assert!(
        main.contains(r#"<input type="hidden" name="site_name" value="alpha">"#),
        "the site must be posted as a hidden field: {main}"
    );
    assert!(
        !main.contains(r#"<select name="site_name""#),
        "the site field must not be a dropdown: {main}"
    );

    // The form posts to the create endpoint.
    assert!(
        main.contains(r#"action="/domains/new""#),
        "the form must post to /domains/new: {main}"
    );

    // The source site travels in the hidden field.
    assert!(
        main.contains(r#"<input type="hidden" name="next_site" value="alpha">"#),
        "the form must carry the source site: {main}"
    );

    // The back link and the Cancel button both leave for the site's own
    // domain list.
    let hrefs: Vec<String> = anchors(&main).into_iter().map(|(href, _)| href).collect();
    assert_eq!(
        hrefs
            .iter()
            .filter(|href| *href == "/site/alpha/domains")
            .count(),
        2,
        "the back link and the Cancel must both point at the site's domain list: {main}"
    );
    assert!(
        !hrefs.iter().any(|href| href == "/domains"),
        "the scoped form must not leave for the global list: {main}"
    );
}

/// The edit-domain form of a site is scoped to that site, and every
/// exit path returns there.
#[test]
fn the_edit_domain_form_scoped_to_a_site_returns_to_that_site() {
    let html = domains_edit_for_site();
    let main = main_of(&html);

    // The update posts to the domain's own endpoint.
    assert!(
        main.contains(r#"action="/api/domains/www.example.com/edit""#),
        "the form must post to the domain's endpoint: {main}"
    );

    // The source site travels in the hidden field.
    assert!(
        main.contains(r#"<input type="hidden" name="next_site" value="alpha">"#),
        "the form must carry the source site: {main}"
    );

    // The back link and the Cancel button both leave for the site's own
    // domain list.
    let hrefs: Vec<String> = anchors(&main).into_iter().map(|(href, _)| href).collect();
    assert_eq!(
        hrefs
            .iter()
            .filter(|href| *href == "/site/alpha/domains")
            .count(),
        2,
        "the back link and the Cancel must both point at the site's domain list: {main}"
    );
    assert!(
        !hrefs.iter().any(|href| href == "/domains"),
        "the scoped form must not leave for the global list: {main}"
    );
}

/// The site form renders the provider-header trust hint for each
/// non-`direct` state and hides it for `direct` (issue #465, R10).
#[test]
fn the_site_form_shows_the_provider_header_trust_hint() {
    fn render(effective_provider: &str, header_trust: &str) -> String {
        SitesNewTemplate {
            site: None,
            action: "create",
            error: None,
            field_error: None,
            active_nav: "sites",
            tunnels: Vec::new(),
            rate_limit: RateLimitPolicy::default(),
            known_bots: Vec::new(),
            rate_limit_bots: Default::default(),
            provider_view: SiteProviderView {
                effective_provider: effective_provider.to_string(),
                header_trust: header_trust.to_string(),
                ..Default::default()
            },
            providers: Vec::new(),
            active_tab: "cdn",
            lang: Lang::En,
        }
        .render()
        .expect("the site form renders")
    }

    // Askama HTML-escapes the apostrophe in the catalog strings.
    let verified = "Provider headers (client IP, country, region) are believed only from peers inside this site&#39;s allowlist.";
    let unverifiable = "This provider publishes no source ranges and the site has no manual ranges, so provider headers are believed from any peer. Add the provider&#39;s ranges below to verify them.";
    let not_fetched = "The provider&#39;s published source range list has not been fetched yet, so provider headers are not believed until it is.";

    let html = render("cloudflare", "verified");
    assert!(html.contains(verified), "missing verified hint: {html}");
    assert!(!html.contains(unverifiable));
    assert!(!html.contains(not_fetched));

    let html = render("custom_lb", "unverifiable");
    assert!(
        html.contains(unverifiable),
        "missing unverifiable hint: {html}"
    );
    assert!(!html.contains(verified));
    assert!(!html.contains(not_fetched));

    let html = render("cloudflare", "not_fetched");
    assert!(
        html.contains(not_fetched),
        "missing not-fetched hint: {html}"
    );
    assert!(!html.contains(verified));
    assert!(!html.contains(unverifiable));

    let html = render("direct", "unverifiable");
    assert!(!html.contains(verified));
    assert!(!html.contains(unverifiable));
    assert!(!html.contains(not_fetched));
}

/// The new-domain form of the global list keeps its current behaviour:
/// no source site, no hidden source field, and every exit path returns
/// to the global list.
#[test]
fn the_new_domain_form_without_a_site_returns_to_the_global_list() {
    let html = domains_new();
    let main = main_of(&html);

    // The site is a dropdown.
    assert!(
        main.contains(r#"<select name="site_name""#),
        "the site field must be a dropdown: {main}"
    );
    assert!(
        !main.contains(r#"<input type="hidden" name="site_name""#),
        "the site must not be locked: {main}"
    );

    // No source site, so no source field.
    assert!(
        !main.contains(r#"name="next_site""#),
        "the form must not carry a source site: {main}"
    );

    // The back link and the Cancel button leave for the global list.
    let hrefs: Vec<String> = anchors(&main).into_iter().map(|(href, _)| href).collect();
    assert_eq!(
        hrefs.iter().filter(|href| *href == "/domains").count(),
        2,
        "the back link and the Cancel must both point at the global list: {main}"
    );
}
