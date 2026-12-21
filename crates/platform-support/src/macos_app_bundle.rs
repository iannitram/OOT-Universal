// SPDX-License-Identifier: MIT
//! macOS `.app` bundle layout, signing identity, MoltenVK ICD, Vulkan lookup,
//! player environment planning, and `Info.plist` rendering helpers.
//!
//! Adapted from `iannitram/universal-libs` `crates/macos/src/app_bundle.rs`
//! and `templates/macos/Info.plist.in`
//! (commits `ca0ab9e35d11ad0a43b530a4b87e98b520fbc98a` and
//! `ea31294e1baf939acffaf97957c923eb217bebd8`, MIT; lineage
//! `iannitram/ACNH-Universal` @ `b7cc8f74405e32454a227ebd36d80239091b688a`,
//! upstream `Nycolazs/ACNHRecomp`, Copyright (c) 2026 BelmanteGu and
//! ACNHRecomp contributors).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::path::{Path, PathBuf};

/// Install-name prefix used for bundled dylibs inside `Contents/Frameworks`.
pub const FRAMEWORKS: &str = "@executable_path/../Frameworks/";

/// Homebrew formula/filename pairs for the Vulkan loader and MoltenVK ICD library.
pub const VULKAN: [(&str, &str); 2] = [
    ("vulkan-loader", "libvulkan.1.dylib"),
    ("molten-vk", "libMoltenVK.dylib"),
];

/// Default Homebrew prefixes, Apple silicon first.
pub const HOMEBREW_PREFIXES: [&str; 2] = ["/opt/homebrew", "/usr/local"];

/// `codesign` ad-hoc signing identity (`"-"`).
pub const AD_HOC: &str = "-";

/// MoltenVK ICD filename placed in `Contents/Resources`.
pub const MOLTENVK_ICD: &str = "MoltenVK_icd.json";

/// Vulkan API version declared in the generated MoltenVK ICD JSON.
pub const MOLTENVK_API_VERSION: &str = "1.4.0";

/// MoltenVK version on which [`MOLTENVK_DEFAULTS`] were measured.
pub const MOLTENVK_MEASURED_ON: &str = "1.4.2";

/// Default MoltenVK environment overrides applied unless already set by the user.
pub const MOLTENVK_DEFAULTS: &[(&str, &str)] = &[("MVK_CONFIG_SYNCHRONOUS_QUEUE_SUBMITS", "1")];

/// Opt-in MoltenVK setting disabling Metal argument buffers.
pub const MOLTENVK_ARGUMENT_BUFFERS_OFF: (&str, &str) =
    ("MVK_CONFIG_USE_METAL_ARGUMENT_BUFFERS", "0");

/// SDL3 environment variable pointing at the Vulkan loader library.
pub const SDL_VULKAN_LIBRARY: &str = "SDL_VULKAN_LIBRARY";

/// Vulkan loader environment variable pointing at the active ICD JSON file(s).
pub const VK_DRIVER_FILES: &str = "VK_DRIVER_FILES";

/// Install-name prefixes considered macOS system libraries/frameworks.
pub const SYSTEM_LINK_PREFIXES: [&str; 2] = ["/usr/lib/", "/System/"];

/// Embedded `Info.plist` XML template with placeholders filled by [`fill_info_plist`].
pub const INFO_PLIST_TEMPLATE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- A -Universal Mac app's Info.plist. From iannitram/ACNH-Universal assets/mac/Info.plist.in at
     b7cc8f74405e (MIT), with the app's names made placeholders. Fill it with
     universal_macos::app_bundle::fill_info_plist, with the same values in the release workflow
     and in the bundle universal-core's mac_app makes from a checkout. The network line is left
     out when the app has no reason for it. -->
<plist version="1.0"><dict>
<key>CFBundleName</key><string>@NAME@</string>
<key>CFBundleIdentifier</key><string>@BUNDLE_ID@</string>
<key>CFBundleExecutable</key><string>@EXECUTABLE@</string>
<key>CFBundleIconFile</key><string>@ICON@</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>@VERSION@</string>
<key>NSHighResolutionCapable</key><true/>
<key>LSApplicationCategoryType</key><string>@CATEGORY@</string>
<!-- Apple silicon only: never run under Rosetta (every binary is arm64, mac_app checks). -->
<key>LSRequiresNativeExecution</key><true/>
<!-- A launcher that waits behind a full-screen player must not be throttled: App Nap would
     slow its timers while the player hides it. -->
<key>LSAppNapIsDisabled</key><true/>
@LOCAL_NETWORK_USAGE@
</dict></plist>
"#;

/// Folder layout inside a macOS `.app` bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppLayout {
    /// `<app>/Contents`.
    pub contents: PathBuf,
    /// `<app>/Contents/MacOS`.
    pub macos: PathBuf,
    /// `<app>/Contents/Frameworks`.
    pub frameworks: PathBuf,
    /// `<app>/Contents/Resources`.
    pub resources: PathBuf,
    /// `<app>/Contents/_CodeSignature`.
    pub signature: PathBuf,
}

impl AppLayout {
    /// Builds the standard bundle folder layout rooted at `app`.
    pub fn of(app: &Path) -> AppLayout {
        let contents = app.join("Contents");
        AppLayout {
            macos: contents.join("MacOS"),
            frameworks: contents.join("Frameworks"),
            resources: contents.join("Resources"),
            signature: contents.join("_CodeSignature"),
            contents,
        }
    }
}

/// Returns the enclosing `<name>.app` path if `exe` lies at `<name>.app/Contents/MacOS/<exe>`.
pub fn enclosing_app(exe: &Path) -> Option<&Path> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    (macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && app.extension()? == "app")
        .then_some(app)
}

/// Builds the Homebrew library path `<prefix>/opt/<formula>/lib/<file>`.
pub fn homebrew_lib(prefix: &Path, formula: &str, file: &str) -> PathBuf {
    prefix.join("opt").join(formula).join("lib").join(file)
}

/// Returns `true` when `link` starts with one of [`SYSTEM_LINK_PREFIXES`].
pub fn is_system_link(link: &str) -> bool {
    SYSTEM_LINK_PREFIXES
        .iter()
        .any(|prefix| link.starts_with(prefix))
}

/// Extracts `<file>` from `@executable_path/../Frameworks/<file>`, or `None` otherwise.
pub fn framework_file(link: &str) -> Option<&str> {
    link.strip_prefix(FRAMEWORKS)
        .filter(|file| !file.is_empty() && !file.contains('/'))
}

/// Chooses the `codesign` identity from an override, `security find-identity` output,
/// and desired certificate name, falling back to [`AD_HOC`].
pub fn signing_identity(
    env_value: Option<&str>,
    find_identity_output: &str,
    wanted: &str,
) -> String {
    match env_value {
        Some(value) if !value.is_empty() => value.to_owned(),
        _ if !wanted.is_empty() && find_identity_output.contains(&format!("\"{wanted}\"")) => {
            wanted.to_owned()
        }
        _ => AD_HOC.to_owned(),
    }
}

/// Renders the `MoltenVK_icd.json` payload pointing at `../Frameworks/libMoltenVK.dylib`.
pub fn moltenvk_icd(api_version: &str) -> String {
    let library = VULKAN[1].1;
    format!(
        "{{\n    \"file_format_version\" : \"1.0.0\",\n    \"ICD\": {{\n        \"library_path\": \"../Frameworks/{library}\",\n        \"api_version\" : \"{api_version}\",\n        \"is_portability_driver\" : true\n    }}\n}}\n"
    )
}

/// Resolves `(loader_path, icd_path)` relative to a player base directory ending in `/`.
pub fn vulkan_paths(base: &str, loader_exists: impl Fn(&str) -> bool) -> (String, String) {
    const RESOURCES: &str = "/Contents/Resources/";
    let loader = VULKAN[0].1;
    let dir = match base.strip_suffix(RESOURCES) {
        Some(root) => {
            let frameworks = format!("{root}/Contents/Frameworks/");
            if loader_exists(&format!("{frameworks}{loader}")) {
                frameworks
            } else {
                format!("{root}/Contents/MacOS/")
            }
        }
        None => base.to_owned(),
    };
    (format!("{dir}{loader}"), format!("{base}{MOLTENVK_ICD}"))
}

/// Computes the ordered environment variables a macOS player should set before
/// loading Vulkan, skipping any variable for which `var(name)` returns `Some`.
pub fn player_env_plan(
    base: Option<&str>,
    moltenvk: &[(&'static str, &'static str)],
    readable: &dyn Fn(&str) -> bool,
    var: &dyn Fn(&str) -> Option<String>,
) -> Vec<(&'static str, String)> {
    let mut plan: Vec<(&'static str, String)> = moltenvk
        .iter()
        .map(|(name, value)| (*name, (*value).to_owned()))
        .collect();
    if let Some(base) = base {
        let (loader, icd) = vulkan_paths(base, readable);
        if readable(&loader) && readable(&icd) {
            plan.push((SDL_VULKAN_LIBRARY, loader));
            plan.push((VK_DRIVER_FILES, icd));
        }
    }
    plan.retain(|(name, _)| var(name).is_none());
    plan
}

/// Placeholder values supplied to [`fill_info_plist`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfoPlist<'a> {
    /// `@NAME@`: `CFBundleName`.
    pub name: &'a str,
    /// `@BUNDLE_ID@`: `CFBundleIdentifier`.
    pub bundle_id: &'a str,
    /// `@EXECUTABLE@`: `CFBundleExecutable`.
    pub executable: &'a str,
    /// `@ICON@`: `CFBundleIconFile` (without `.icns`).
    pub icon: &'a str,
    /// `@CATEGORY@`: `LSApplicationCategoryType`.
    pub category: &'a str,
    /// `@VERSION@`: `CFBundleShortVersionString`.
    pub version: &'a str,
    /// `@LOCAL_NETWORK_USAGE@`: optional `NSLocalNetworkUsageDescription`.
    pub local_network_usage: Option<&'a str>,
}

fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// Fills `template` (typically [`INFO_PLIST_TEMPLATE`]) with XML-escaped `values`.
///
/// Returns an error if any required value is empty or if any uppercase `@PLACEHOLDER@`
/// token remains unfilled in the rendered output.
pub fn fill_info_plist(template: &str, values: &InfoPlist<'_>) -> Result<String, String> {
    let required = [
        ("@NAME@", values.name),
        ("@BUNDLE_ID@", values.bundle_id),
        ("@EXECUTABLE@", values.executable),
        ("@ICON@", values.icon),
        ("@CATEGORY@", values.category),
        ("@VERSION@", values.version),
    ];
    let mut out = template.to_owned();
    for (placeholder, value) in required {
        if value.is_empty() {
            return Err(format!("Info.plist: {placeholder} has no value"));
        }
        out = out.replace(placeholder, &xml_escape(value));
    }
    let network = values
        .local_network_usage
        .map(|reason| {
            format!(
                "<key>NSLocalNetworkUsageDescription</key><string>{}</string>",
                xml_escape(reason)
            )
        })
        .unwrap_or_default();
    out = out
        .lines()
        .filter_map(|line| match line.trim() {
            "@LOCAL_NETWORK_USAGE@" if network.is_empty() => None,
            "@LOCAL_NETWORK_USAGE@" => Some(network.clone()),
            _ => Some(line.to_owned()),
        })
        .collect::<Vec<_>>()
        .join("\n");
    out.push('\n');
    let mut rest = out.as_str();
    while let Some(start) = rest.find('@') {
        let after = &rest[start + 1..];
        if let Some(end) = after.find('@') {
            let word = &after[..end];
            if !word.is_empty() && word.chars().all(|c| c.is_ascii_uppercase() || c == '_') {
                return Err(format!("Info.plist: @{word}@ is not filled"));
            }
        }
        rest = after;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CERT: &str = "Example Universal Signing";

    #[test]
    fn signing_identity_precedence() {
        assert_eq!(signing_identity(Some("Other"), "", CERT), "Other");
        assert_eq!(signing_identity(Some("-"), "", CERT), "-");
        let listing = "  1) 376B... \"Example Universal Signing\" (CSSMERR_TP_NOT_TRUSTED)";
        assert_eq!(signing_identity(Some(""), listing, CERT), CERT);
        assert_eq!(
            signing_identity(Some(""), "0 valid identities found", CERT),
            AD_HOC
        );
        assert_eq!(signing_identity(None, "", CERT), AD_HOC);
        assert_eq!(signing_identity(None, "\"\"", ""), AD_HOC);
        let longer = "  1) 376B... \"Example Universal Signing Old\"";
        assert_eq!(signing_identity(Some(""), longer, CERT), AD_HOC);
    }

    #[test]
    fn vulkan_paths_and_env_plan() {
        let base = "/Applications/Game.app/Contents/Resources/";
        let (loader, icd) = vulkan_paths(base, |_| true);
        assert_eq!(
            loader,
            "/Applications/Game.app/Contents/Frameworks/libvulkan.1.dylib"
        );
        assert_eq!(
            icd,
            "/Applications/Game.app/Contents/Resources/MoltenVK_icd.json"
        );

        let none = |_: &str| None;
        let plan = player_env_plan(Some(base), MOLTENVK_DEFAULTS, &|_| true, &none);
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0].0, "MVK_CONFIG_SYNCHRONOUS_QUEUE_SUBMITS");
        assert_eq!(plan[1].0, SDL_VULKAN_LIBRARY);
        assert_eq!(plan[2].0, VK_DRIVER_FILES);

        let set = |name: &str| (name == SDL_VULKAN_LIBRARY).then(String::new);
        let list = [MOLTENVK_DEFAULTS[0], MOLTENVK_ARGUMENT_BUFFERS_OFF];
        let plan = player_env_plan(Some(base), &list, &|_| true, &set);
        let names: Vec<_> = plan.iter().map(|(n, _)| *n).collect();
        assert_eq!(
            names,
            [
                "MVK_CONFIG_SYNCHRONOUS_QUEUE_SUBMITS",
                "MVK_CONFIG_USE_METAL_ARGUMENT_BUFFERS",
                VK_DRIVER_FILES,
            ]
        );
    }

    #[test]
    fn layout_links_and_icd() {
        let app = Path::new("Game.app");
        let layout = AppLayout::of(app);
        assert_eq!(layout.macos, app.join("Contents").join("MacOS"));
        assert_eq!(layout.frameworks, app.join("Contents").join("Frameworks"));
        assert_eq!(layout.resources, app.join("Contents").join("Resources"));
        assert_eq!(
            layout.signature,
            app.join("Contents").join("_CodeSignature")
        );

        assert_eq!(
            enclosing_app(&app.join("Contents").join("MacOS").join("launcher")),
            Some(app)
        );
        assert_eq!(enclosing_app(Path::new("launcher")), None);

        assert!(is_system_link("/usr/lib/libSystem.B.dylib"));
        assert!(is_system_link(
            "/System/Library/Frameworks/Metal.framework/Metal"
        ));
        assert!(!is_system_link("/usr/local/lib/libz.dylib"));
        assert_eq!(
            framework_file("@executable_path/../Frameworks/libvulkan.1.dylib"),
            Some("libvulkan.1.dylib")
        );
        assert_eq!(framework_file("@executable_path/../Frameworks/a/b"), None);
        assert_eq!(framework_file("@rpath/libx.dylib"), None);
        assert_eq!(
            homebrew_lib(Path::new("/opt/homebrew"), "molten-vk", "libMoltenVK.dylib"),
            Path::new("/opt/homebrew")
                .join("opt")
                .join("molten-vk")
                .join("lib")
                .join("libMoltenVK.dylib")
        );

        let icd = moltenvk_icd(MOLTENVK_API_VERSION);
        assert!(icd.contains("\"library_path\": \"../Frameworks/libMoltenVK.dylib\""));
        assert!(icd.contains("\"is_portability_driver\" : true"));
    }

    #[test]
    fn info_plist_fill_escape_and_errors() {
        let values = InfoPlist {
            name: "A & B",
            bundle_id: "io.github.example.game",
            executable: "launcher",
            icon: "game",
            category: "public.app-category.games",
            version: "1.2.3",
            local_network_usage: Some("Finds <other> & 'more'"),
        };
        let plist = fill_info_plist(INFO_PLIST_TEMPLATE, &values).unwrap();
        assert!(plist.contains("<string>A &amp; B</string>"));
        assert!(plist.contains("Finds &lt;other&gt; &amp; &apos;more&apos;"));
        assert!(plist.contains("<key>LSRequiresNativeExecution</key><true/>"));

        let empty = InfoPlist {
            version: "",
            ..values.clone()
        };
        assert_eq!(
            fill_info_plist(INFO_PLIST_TEMPLATE, &empty).unwrap_err(),
            "Info.plist: @VERSION@ has no value"
        );
        let extra = format!("{INFO_PLIST_TEMPLATE}<!-- @UNFILLED_KEY@ -->");
        assert_eq!(
            fill_info_plist(&extra, &values).unwrap_err(),
            "Info.plist: @UNFILLED_KEY@ is not filled"
        );
    }
}
