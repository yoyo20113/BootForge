//! "Windows User Experience" options (like Rufus's dialog), applied through an
//! autounattend.xml file placed at the root of the drive. It only affects an installation
//! started from this drive.

use crate::image::Arch;
#[cfg(windows)]
use crate::shell;

#[derive(Clone, Debug, PartialEq)]
pub struct WinOptions {
    /// Remove the 4 GB RAM, Secure Boot and TPM 2.0 requirements.
    pub bypass_hardware: bool,
    /// Remove the online Microsoft account requirement.
    pub bypass_online_account: bool,
    /// Create a local account with this name (password set at first sign-in).
    pub local_account: Option<String>,
    /// Reuse this computer's keyboard language, formats and time zone.
    pub same_regional_settings: bool,
    /// Disable data collection (answers "no" to the privacy questions).
    pub disable_data_collection: bool,
    /// Disable BitLocker automatic device encryption.
    pub disable_bitlocker: bool,

    // --- Anti-bloatware (applied by a script run during the specialize pass) ---
    /// Remove preinstalled apps (Clipchamp, News, Solitaire, Teams…).
    pub remove_bloatware: bool,
    /// Also remove the Xbox apps and the Game Bar.
    pub remove_xbox: bool,
    /// Disable ads, suggestions, tips and silently installed apps.
    pub disable_ads: bool,
    /// Remove Copilot and turn off Recall.
    pub disable_copilot: bool,
    /// Disable Bing web results in the Start menu search.
    pub disable_web_search: bool,
    /// Remove Widgets (news and weather on the taskbar).
    pub disable_widgets: bool,
    /// Don't install OneDrive for new users.
    pub no_onedrive: bool,
}

impl Default for WinOptions {
    fn default() -> Self {
        Self {
            bypass_hardware: true,
            bypass_online_account: true,
            local_account: None,
            same_regional_settings: false,
            disable_data_collection: false,
            disable_bitlocker: false,
            remove_bloatware: true,
            remove_xbox: false,
            disable_ads: true,
            disable_copilot: true,
            disable_web_search: true,
            disable_widgets: true,
            no_onedrive: false,
        }
    }
}

impl WinOptions {
    pub fn any(&self) -> bool {
        self.bypass_hardware
            || self.bypass_online_account
            || self.local_account.is_some()
            || self.same_regional_settings
            || self.disable_data_collection
            || self.disable_bitlocker
            || self.debloat()
    }

    pub fn debloat(&self) -> bool {
        self.remove_bloatware
            || self.remove_xbox
            || self.disable_ads
            || self.disable_copilot
            || self.disable_web_search
            || self.disable_widgets
            || self.no_onedrive
    }
}

/// Preinstalled apps removed by "remove_bloatware" (provisioned package names).
pub const BLOATWARE: &[&str] = &[
    "Clipchamp.Clipchamp",
    "Microsoft.549981C3F5F10", // Cortana
    "Microsoft.BingFinance",
    "Microsoft.BingNews",
    "Microsoft.BingSearch",
    "Microsoft.BingSports",
    "Microsoft.BingWeather",
    "Microsoft.GetHelp",
    "Microsoft.Getstarted", // Tips
    "Microsoft.Messaging",
    "Microsoft.Microsoft3DViewer",
    "Microsoft.MicrosoftOfficeHub", // Microsoft 365 (Office) hub
    "Microsoft.MicrosoftSolitaireCollection",
    "Microsoft.MixedReality.Portal",
    "Microsoft.MSPaint", // Paint 3D (the new Paint is Microsoft.Paint and is kept)
    "Microsoft.Office.OneNote",
    "Microsoft.OneConnect",
    "Microsoft.OutlookForWindows", // new Outlook
    "Microsoft.People",
    "Microsoft.PowerAutomateDesktop",
    "Microsoft.Print3D",
    "Microsoft.SkypeApp",
    "Microsoft.Todos",
    "Microsoft.Wallet",
    "Microsoft.Windows.DevHome",
    "Microsoft.WindowsFeedbackHub",
    "Microsoft.WindowsMaps",
    "Microsoft.YourPhone", // Phone Link
    "Microsoft.ZuneVideo", // Movies & TV
    "MicrosoftCorporationII.MicrosoftFamily",
    "microsoft.windowscommunicationsapps", // Mail and Calendar
    "MicrosoftTeams",
    "MSTeams",
];

pub const XBOX: &[&str] = &[
    "Microsoft.GamingApp",
    "Microsoft.Xbox.TCUI",
    "Microsoft.XboxApp",
    "Microsoft.XboxGameOverlay",
    "Microsoft.XboxGamingOverlay",
    "Microsoft.XboxIdentityProvider",
    "Microsoft.XboxSpeechToTextOverlay",
];

pub const COPILOT: &[&str] = &["Microsoft.Copilot", "Microsoft.Windows.Ai.Copilot.Provider"];

pub const WIDGETS: &[&str] = &["MicrosoftWindows.Client.WebExperience"];

/// Where the script goes on the drive: Windows Setup copies `sources\$OEM$\$$` into `C:\Windows`.
pub const SCRIPT_ON_DRIVE: &str = r"sources\$OEM$\$$\Setup\Scripts\BootForge-debloat.ps1";
const SCRIPT_IN_WINDOWS: &str = r"%SystemRoot%\Setup\Scripts\BootForge-debloat.ps1";

/// What to put on the drive for the Windows options.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Answer {
    pub xml: String,
    /// Anti-bloatware PowerShell script (to write at `SCRIPT_ON_DRIVE`).
    pub script: Option<String>,
}

/// PowerShell script run as SYSTEM during the specialize pass, before any user exists:
/// removed apps are deprovisioned for every future account, and the per-user settings
/// go into the default user profile.
pub fn debloat_script(o: &WinOptions) -> Option<String> {
    if !o.debloat() {
        return None;
    }
    let mut apps: Vec<&str> = vec![];
    if o.remove_bloatware {
        apps.extend(BLOATWARE);
    }
    if o.remove_xbox {
        apps.extend(XBOX);
    }
    if o.disable_copilot {
        apps.extend(COPILOT);
    }
    if o.disable_widgets {
        apps.extend(WIDGETS);
    }

    let mut s = String::from(
        "# Created by BootForge. Runs once during Windows Setup (specialize pass).\r\n\
         $ErrorActionPreference = 'Continue'\r\n\
         Start-Transcript -Path \"$env:SystemRoot\\Setup\\Scripts\\BootForge-debloat.log\" -Append | Out-Null\r\n\
         function Set-Dword($Path, $Name, $Value) {\r\n\
         \x20   # Only create missing keys: New-Item -Force on an existing key empties it.\r\n\
         \x20   if (-not (Test-Path -LiteralPath $Path)) { New-Item -Path $Path -Force | Out-Null }\r\n\
         \x20   New-ItemProperty -Path $Path -Name $Name -Value $Value -PropertyType DWord -Force | Out-Null\r\n\
         }\r\n",
    );

    if !apps.is_empty() {
        s += "\r\n# --- Remove preinstalled apps for every future user ---\r\n$apps = @(\r\n";
        for a in &apps {
            s += &format!("    '{a}'\r\n");
        }
        s += ")\r\n\
             $deprov = 'HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Appx\\AppxAllUserStore\\Deprovisioned'\r\n\
             foreach ($p in Get-AppxProvisionedPackage -Online) {\r\n\
             \x20   if ($apps -contains $p.DisplayName) {\r\n\
             \x20       Write-Output \"Removing $($p.DisplayName)\"\r\n\
             \x20       Remove-AppxProvisionedPackage -Online -PackageName $p.PackageName | Out-Null\r\n\
             \x20       # Keeps feature updates from reinstalling it\r\n\
             \x20       $k = \"$deprov\\$($p.DisplayName)_$($p.PublisherId)\"\r\n\
             \x20       if (-not (Test-Path -LiteralPath $k)) { New-Item -Path $k -Force | Out-Null }\r\n\
             \x20   }\r\n\
             }\r\n";
    }

    // Machine-wide policies
    let mut hklm: Vec<(&str, &str, u32)> = vec![];
    if o.disable_ads {
        hklm.push((r"SOFTWARE\Policies\Microsoft\Windows\CloudContent", "DisableWindowsConsumerFeatures", 1));
        hklm.push((r"SOFTWARE\Policies\Microsoft\Windows\CloudContent", "DisableConsumerAccountStateContent", 1));
        hklm.push((r"SOFTWARE\Policies\Microsoft\Windows\CloudContent", "DisableSoftLanding", 1));
    }
    if o.disable_copilot {
        hklm.push((r"SOFTWARE\Policies\Microsoft\Windows\WindowsCopilot", "TurnOffWindowsCopilot", 1));
        hklm.push((r"SOFTWARE\Policies\Microsoft\Windows\WindowsAI", "DisableAIDataAnalysis", 1));
        hklm.push((r"SOFTWARE\Policies\Microsoft\Windows\WindowsAI", "AllowRecallEnablement", 0));
    }
    if o.disable_widgets {
        hklm.push((r"SOFTWARE\Policies\Microsoft\Dsh", "AllowNewsAndInterests", 0));
    }
    if !hklm.is_empty() {
        s += "\r\n# --- Machine policies ---\r\n";
        for (k, n, v) in &hklm {
            s += &format!("Set-Dword 'HKLM:\\{k}' '{n}' {v}\r\n");
        }
    }

    // Default user profile: copied into every new account
    let cdm = r"Software\Microsoft\Windows\CurrentVersion\ContentDeliveryManager";
    let adv = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced";
    let mut hku: Vec<(&str, &str, u32)> = vec![];
    if o.disable_ads {
        for n in [
            "ContentDeliveryAllowed",
            "FeatureManagementEnabled",
            "OemPreInstalledAppsEnabled",
            "PreInstalledAppsEnabled",
            "PreInstalledAppsEverEnabled",
            "SilentInstalledAppsEnabled",
            "SoftLandingEnabled",
            "SubscribedContentEnabled",
            "SystemPaneSuggestionsEnabled",
            "RotatingLockScreenOverlayEnabled",
            "SubscribedContent-310093Enabled",
            "SubscribedContent-338387Enabled",
            "SubscribedContent-338388Enabled",
            "SubscribedContent-338389Enabled",
            "SubscribedContent-338393Enabled",
            "SubscribedContent-353694Enabled",
            "SubscribedContent-353696Enabled",
            "SubscribedContent-353698Enabled",
        ] {
            hku.push((cdm, n, 0));
        }
        hku.push((adv, "Start_IrisRecommendations", 0));
        hku.push((adv, "ShowSyncProviderNotifications", 0));
        hku.push((r"Software\Microsoft\Windows\CurrentVersion\UserProfileEngagement", "ScoobeSystemSettingEnabled", 0));
        hku.push((r"Software\Microsoft\Windows\CurrentVersion\Privacy", "TailoredExperiencesWithDiagnosticDataEnabled", 0));
        hku.push((r"Software\Microsoft\Windows\CurrentVersion\AdvertisingInfo", "Enabled", 0));
    }
    if o.disable_copilot {
        hku.push((r"Software\Policies\Microsoft\Windows\WindowsCopilot", "TurnOffWindowsCopilot", 1));
        hku.push((adv, "ShowCopilotButton", 0));
    }
    if o.disable_web_search {
        hku.push((r"Software\Policies\Microsoft\Windows\Explorer", "DisableSearchBoxSuggestions", 1));
        hku.push((r"Software\Microsoft\Windows\CurrentVersion\Search", "BingSearchEnabled", 0));
    }
    if o.disable_widgets {
        hku.push((adv, "TaskbarDa", 0));
    }
    if !hku.is_empty() || o.no_onedrive {
        s += "\r\n# --- Default user profile ---\r\n\
              reg.exe load 'HKU\\BootForgeDefault' \"$env:SystemDrive\\Users\\Default\\NTUSER.DAT\" | Out-Null\r\n\
              $u = 'Registry::HKEY_USERS\\BootForgeDefault'\r\n";
        for (k, n, v) in &hku {
            s += &format!("Set-Dword \"$u\\{k}\" '{n}' {v}\r\n");
        }
        if o.no_onedrive {
            s += "Remove-ItemProperty -Path \"$u\\Software\\Microsoft\\Windows\\CurrentVersion\\Run\" -Name 'OneDriveSetup' -ErrorAction SilentlyContinue\r\n\
                  Remove-Item \"$env:SystemDrive\\Users\\Default\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\OneDrive.lnk\" -Force -ErrorAction SilentlyContinue\r\n";
        }
        s += "[GC]::Collect(); Start-Sleep -Seconds 1\r\nreg.exe unload 'HKU\\BootForgeDefault' | Out-Null\r\n";
    }

    s += "\r\nStop-Transcript | Out-Null\r\n";
    Some(s)
}

#[derive(Clone, Debug)]
pub struct Regional {
    pub input_locale: String,
    pub system_locale: String,
    pub user_locale: String,
    pub time_zone: String,
}

/// Regional settings of the current user.
#[cfg(not(windows))]
pub fn current_regional() -> Result<Regional, String> {
    Err("Regional settings can only be copied from Windows.".into())
}

#[cfg(windows)]
pub fn current_regional() -> Result<Regional, String> {
    let (code, out) = shell::powershell(
        "$c = (Get-Culture).Name; $s = (Get-WinSystemLocale).Name; \
         $k = @((Get-WinUserLanguageList)[0].InputMethodTips)[0]; $t = (Get-TimeZone).Id; \
         \"$k|$s|$c|$t\"",
    )?;
    let line = out.trim().lines().last().unwrap_or("").to_string();
    let p: Vec<&str> = line.split('|').map(str::trim).collect();
    if code != 0 || p.len() != 4 || p.iter().any(|x| x.is_empty()) {
        return Err(format!("Cannot read regional settings: {}", out.trim()));
    }
    Ok(Regional {
        input_locale: p[0].into(),
        system_locale: p[1].into(),
        user_locale: p[2].into(),
        time_zone: p[3].into(),
    })
}

/// Builds the autounattend.xml file (and the anti-bloatware script), or None if no option is ticked.
pub fn build(o: &WinOptions, arch: Arch, regional: Option<&Regional>) -> Option<Answer> {
    if !o.any() {
        return None;
    }
    let arch = if arch == Arch::Arm64 { "arm64" } else { "amd64" };
    let comp = |name: &str| {
        format!(
            r#"<component name="{name}" processorArchitecture="{arch}" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">"#
        )
    };
    let mut x = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <!-- Created by BootForge -->\n\
         <unattend xmlns=\"urn:schemas-microsoft-com:unattend\" xmlns:wcm=\"http://schemas.microsoft.com/WMIConfig/2002/State\">\n",
    );

    // --- windowsPE: bypass the installer's hardware checks ---
    if o.bypass_hardware {
        x += "  <settings pass=\"windowsPE\">\n    ";
        x += &comp("Microsoft-Windows-Setup");
        x += "\n      <RunSynchronous>\n";
        for (i, v) in ["BypassTPMCheck", "BypassSecureBootCheck", "BypassRAMCheck"].iter().enumerate() {
            x += &run_sync(i + 1, &format!(r"reg add HKLM\SYSTEM\Setup\LabConfig /v {v} /t REG_DWORD /d 1 /f"));
        }
        x += "      </RunSynchronous>\n    </component>\n  </settings>\n";
    }

    // --- specialize: optional Microsoft account, BitLocker, anti-bloatware script ---
    let mut special: Vec<String> = vec![];
    if o.bypass_online_account {
        special.push(r"reg add HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\OOBE /v BypassNRO /t REG_DWORD /d 1 /f".into());
    }
    if o.disable_bitlocker {
        special.push(r"reg add HKLM\SYSTEM\CurrentControlSet\Control\BitLocker /v PreventDeviceEncryption /t REG_DWORD /d 1 /f".into());
    }
    let script = debloat_script(o);
    if script.is_some() {
        special.push(format!(
            r#"cmd.exe /c powershell.exe -NoProfile -ExecutionPolicy Bypass -File "{SCRIPT_IN_WINDOWS}""#
        ));
    }
    if !special.is_empty() {
        x += "  <settings pass=\"specialize\">\n    ";
        x += &comp("Microsoft-Windows-Deployment");
        x += "\n      <RunSynchronous>\n";
        for (i, c) in special.iter().enumerate() {
            x += &run_sync(i + 1, c);
        }
        x += "      </RunSynchronous>\n    </component>\n  </settings>\n";
    }

    // --- oobeSystem: region, privacy, local account ---
    let regional = regional.filter(|_| o.same_regional_settings);
    if regional.is_some() || o.disable_data_collection || o.local_account.is_some() {
        x += "  <settings pass=\"oobeSystem\">\n";
        if let Some(r) = regional {
            x += "    ";
            x += &comp("Microsoft-Windows-International-Core");
            x += &format!(
                "\n      <InputLocale>{}</InputLocale>\n      <SystemLocale>{}</SystemLocale>\n      <UserLocale>{}</UserLocale>\n    </component>\n",
                esc(&r.input_locale),
                esc(&r.system_locale),
                esc(&r.user_locale)
            );
        }
        x += "    ";
        x += &comp("Microsoft-Windows-Shell-Setup");
        x += "\n";
        if let Some(name) = &o.local_account {
            let n = esc(name);
            x += "      <FirstLogonCommands>\n";
            for (i, c) in [
                format!("net user &quot;{n}&quot; /logonpasswordchg:yes"),
                "net accounts /maxpwage:unlimited".to_string(),
            ]
            .iter()
            .enumerate()
            {
                x += &format!(
                    "        <SynchronousCommand wcm:action=\"add\">\n          <Order>{}</Order>\n          <CommandLine>{c}</CommandLine>\n        </SynchronousCommand>\n",
                    i + 1
                );
            }
            x += "      </FirstLogonCommands>\n";
        }
        if o.disable_data_collection || o.local_account.is_some() {
            x += "      <OOBE>\n";
            if o.local_account.is_some() {
                x += "        <HideOnlineAccountScreens>true</HideOnlineAccountScreens>\n";
            }
            if o.disable_data_collection {
                x += "        <ProtectYourPC>3</ProtectYourPC>\n";
            }
            x += "      </OOBE>\n";
        }
        if let Some(r) = regional {
            x += &format!("      <TimeZone>{}</TimeZone>\n", esc(&r.time_zone));
        }
        if let Some(name) = &o.local_account {
            x += &format!(
                "      <UserAccounts>\n        <LocalAccounts>\n          <LocalAccount wcm:action=\"add\">\n            \
                 <Name>{n}</Name>\n            <DisplayName>{n}</DisplayName>\n            <Group>Administrators</Group>\n            \
                 <Password>\n              <Value></Value>\n              <PlainText>true</PlainText>\n            </Password>\n          \
                 </LocalAccount>\n        </LocalAccounts>\n      </UserAccounts>\n",
                n = esc(name)
            );
        }
        x += "    </component>\n  </settings>\n";
    }

    x += "</unattend>\n";
    Some(Answer { xml: x, script })
}

fn run_sync(order: usize, path: &str) -> String {
    format!(
        "        <RunSynchronousCommand wcm:action=\"add\">\n          <Order>{order}</Order>\n          <Path>{}</Path>\n        </RunSynchronousCommand>\n",
        esc(path)
    )
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// Valid Windows account name (20 characters max, no forbidden characters).
pub fn clean_account_name(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '"' | '/' | '\\' | '[' | ']' | ':' | ';' | '|' | '=' | ',' | '+' | '*' | '?' | '<' | '>' | '@'))
        .take(20)
        .collect::<String>()
        .trim()
        .trim_end_matches('.')
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_selected_gives_none() {
        let o = WinOptions {
            bypass_hardware: false,
            bypass_online_account: false,
            remove_bloatware: false,
            disable_ads: false,
            disable_copilot: false,
            disable_web_search: false,
            disable_widgets: false,
            ..Default::default()
        };
        assert!(build(&o, Arch::X64, None).is_none());
        assert!(debloat_script(&o).is_none());
    }

    #[test]
    fn script_follows_options() {
        let o = WinOptions { remove_xbox: true, no_onedrive: true, ..Default::default() };
        let s = debloat_script(&o).unwrap();
        assert!(s.contains("'Clipchamp.Clipchamp'"));
        assert!(s.contains("'Microsoft.GamingApp'"));
        assert!(s.contains("'Microsoft.Copilot'"));
        assert!(s.contains("OneDriveSetup"));
        assert!(s.contains("SilentInstalledAppsEnabled"));
        assert!(s.is_ascii(), "PowerShell 5.1 reads BOM-less scripts as ANSI");
        assert!(!s.contains("-Force | Out-Null\r\n    New-ItemProperty"), "New-Item -Force would empty existing keys");
        let o = WinOptions { remove_bloatware: false, disable_copilot: false, ..Default::default() };
        let s = debloat_script(&o).unwrap();
        assert!(!s.contains("Clipchamp") && !s.contains("Microsoft.Copilot") && !s.contains("OneDriveSetup"));
    }

    #[test]
    fn full_xml_is_well_formed_enough() {
        let o = WinOptions {
            local_account: Some("Élise & co".into()),
            same_regional_settings: true,
            disable_data_collection: true,
            disable_bitlocker: true,
            ..Default::default()
        };
        let r = Regional {
            input_locale: "040C:0000040C".into(),
            system_locale: "fr-FR".into(),
            user_locale: "fr-FR".into(),
            time_zone: "Romance Standard Time".into(),
        };
        let a = build(&o, Arch::X64, Some(&r)).unwrap();
        let x = a.xml;
        assert!(a.script.is_some());
        for needle in [
            "BootForge-debloat.ps1",
            "BypassTPMCheck",
            "BypassNRO",
            "PreventDeviceEncryption",
            "<ProtectYourPC>3</ProtectYourPC>",
            "<TimeZone>Romance Standard Time</TimeZone>",
            "<Name>Élise &amp; co</Name>",
            "processorArchitecture=\"amd64\"",
        ] {
            assert!(x.contains(needle), "missing {needle}");
        }
        // balanced tags
        for tag in ["settings", "component", "RunSynchronous", "UserAccounts", "OOBE"] {
            let open = x.matches(&format!("<{tag}>")).count() + x.matches(&format!("<{tag} ")).count();
            assert_eq!(open, x.matches(&format!("</{tag}>")).count(), "{tag}");
        }
    }

    #[test]
    #[ignore]
    fn regional_from_this_pc() {
        println!("{:?}", current_regional().unwrap());
    }
}

#[cfg(test)]
mod xml_check {
    /// Writes a full autounattend.xml for external validation: `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn write_sample() {
        let r = super::current_regional().ok();
        let o = super::WinOptions {
            local_account: Some("Test".into()),
            same_regional_settings: true,
            disable_data_collection: true,
            disable_bitlocker: true,
            ..Default::default()
        };
        let o = super::WinOptions { remove_xbox: true, no_onedrive: true, ..o };
        let a = super::build(&o, crate::image::Arch::X64, r.as_ref()).unwrap();
        std::fs::write(std::env::temp_dir().join("bootforge_autounattend.xml"), a.xml).unwrap();
        std::fs::write(std::env::temp_dir().join("BootForge-debloat.ps1"), a.script.unwrap()).unwrap();
    }
}
