// SPDX-License-Identifier: GPL-3.0-only
//! Application details and credits.

use std::sync::OnceLock;

use cpui::{Bitmap, IconName, Ui};

use crate::ui::shell::AradForgeApp;

const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
const LICENSE: &str = env!("CARGO_PKG_LICENSE");
const COMMUNITY: [(&str, IconName, &str); 3] = [
    ("提交 Issue", IconName::MessageSquare, "/issues/new"),
    (
        "贡献指南",
        IconName::GitPullRequest,
        "/blob/HEAD/CONTRIBUTING.md",
    ),
    ("贡献者名单", IconName::Users, "/graphs/contributors"),
];

struct AboutAuthor {
    name: &'static str,
    email: Option<&'static str>,
    avatar: Option<Bitmap>,
}

impl AboutAuthor {
    fn from_assets(profile: &'static [u8], avatar: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(profile).ok()?;
        let mut lines = text.trim_start_matches('\u{feff}').lines().map(str::trim);
        let name = lines.next().filter(|name| !name.is_empty())?;
        let email = lines.next().filter(|email| !email.is_empty());
        Some(Self {
            name,
            email,
            avatar: Bitmap::from_png(avatar).ok(),
        })
    }

    fn embedded() -> Option<&'static Self> {
        static AUTHOR: OnceLock<Option<AboutAuthor>> = OnceLock::new();
        AUTHOR
            .get_or_init(|| {
                Self::from_assets(
                    include_bytes!(concat!(env!("OUT_DIR"), "/about-author.txt")),
                    include_bytes!("../../../assets/about-avatar.png"),
                )
            })
            .as_ref()
    }

    fn render(&self, ui: &mut Ui<'_>) {
        detail_row(ui, "作者", |ui| {
            ui.row().min_w(0).items_center().gap(8).children(|ui| {
                let avatar = ui.avatar(self.name).size(24);
                drop(match &self.avatar {
                    Some(bitmap) => avatar.image(bitmap),
                    None => avatar,
                });
                ui.text(self.name).text_sm().font_medium().truncate();
                if let Some(email) = self.email {
                    ui.text(email).text_sm().muted().truncate();
                    if ui
                        .button("复制邮箱")
                        .icon(IconName::Copy)
                        .icon_only()
                        .small()
                        .ghost()
                        .tooltip("复制邮箱")
                        .clicked()
                    {
                        ui.copy_text(email);
                        ui.toast("邮箱已复制");
                    }
                }
            });
        });
    }
}

fn render_version(ui: &mut Ui<'_>) {
    ui.row()
        .w_fill()
        .items_center()
        .justify_between()
        .gap(16)
        .children(|ui| {
            ui.column().gap(4).children(|ui| {
                ui.text("阿拉德锻炉").font_medium();
                ui.text("PVF / NPK 资源编辑器").text_sm().muted();
            });
            ui.column().max_w(200).items_end().gap(4).children(|ui| {
                ui.row().items_center().gap(6).children(|ui| {
                    ui.text("版本").text_sm().muted();
                    ui.text(env!("CARGO_PKG_VERSION")).text_sm().font_medium();
                });
                if let Some(revision) = option_env!("ARAD_FORGE_GIT_REVISION") {
                    ui.row().items_center().gap(6).children(|ui| {
                        ui.text("构建").text_sm().muted();
                        ui.text(revision).text_sm().muted();
                    });
                    if let Some(branch) = option_env!("ARAD_FORGE_GIT_BRANCH") {
                        ui.text(branch).text_sm().muted().truncate();
                    }
                }
            });
        });
}

fn detail_row(ui: &mut Ui<'_>, label: &str, value: impl FnOnce(&mut Ui<'_>)) {
    let theme = ui.theme();
    ui.row()
        .w_fill()
        .min_h(theme.control_height_sm)
        .items_center()
        .gap(14)
        .children(|ui| {
            ui.text(label).w(4.5 * theme.font_size_sm).text_sm().muted();
            value(ui);
        });
}

#[cfg(windows)]
fn open_in_browser(url: &str) -> bool {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};

    let wide: Vec<_> = url.encode_utf16().chain([0]).collect();
    // SAFETY: The repository URL is NUL-terminated and lives through the call.
    // Null optional arguments select the system's default handler.
    let result = unsafe {
        ShellExecuteW(
            null_mut(),
            null(),
            wide.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    result as usize > 32
}

#[cfg(all(unix, not(target_os = "macos")))]
fn open_in_browser(url: &str) -> bool {
    use std::process::{Command, Stdio};

    let child = Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    // Reap the helper in the background so it does not linger as a zombie.
    child.is_ok_and(|mut child| {
        std::thread::spawn(move || child.wait());
        true
    })
}

fn open_project_link(ui: &mut Ui<'_>, live: bool, path: &str) {
    let url = format!("{REPOSITORY}{path}");
    #[cfg(any(windows, all(unix, not(target_os = "macos"))))]
    if live && open_in_browser(&url) {
        return;
    }
    ui.copy_text(url);
    ui.toast(if live && !cfg!(target_os = "macos") {
        "无法打开浏览器，链接已复制"
    } else {
        "链接已复制"
    });
}

fn render_details(ui: &mut Ui<'_>, live: bool) {
    ui.column().w_fill().gap(8).children(|ui| {
        if let Some(author) = AboutAuthor::embedded() {
            author.render(ui);
        }
        for (label, value, path) in [
            ("项目地址", REPOSITORY, ""),
            ("开源许可", LICENSE, "/blob/HEAD/LICENSE"),
        ] {
            detail_row(ui, label, |ui| {
                if ui
                    .button(value)
                    .link()
                    .small()
                    .icon_end(IconName::ExternalLink)
                    .clicked()
                {
                    open_project_link(ui, live, path);
                }
            });
        }
        detail_row(ui, "特别感谢", |ui| {
            ui.text("拾君，以及每一位提交代码、完善文档或反馈问题的朋友。")
                .text_sm();
        });
    });
}

impl AradForgeApp {
    pub(crate) fn render_about_dialog(&mut self, ui: &mut Ui<'_>) {
        if std::mem::take(&mut self.dialogs.pending_open_about) {
            ui.open_dialog("about");
        }
        let closed = ui.dialog("about").title("关于 AradForge").children(|ui| {
            ui.column().w_fill().gap(14).children(|ui| {
                render_version(ui);
                ui.separator();
                render_details(ui, self.enable_live_services);
                ui.separator();
                ui.row()
                    .w_fill()
                    .items_center()
                    .justify_between()
                    .children(|ui| {
                        ui.row().gap(8).children(|ui| {
                            for (label, icon, path) in COMMUNITY {
                                if ui.button(label).icon(icon).small().outline().clicked() {
                                    open_project_link(ui, self.enable_live_services, path);
                                }
                            }
                        });
                        ui.button("关闭").small().w(64).outline().clicked()
                    })
            })
        });
        if closed == Some(true) {
            ui.close_dialog("about");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AboutAuthor;

    #[test]
    fn author_profile_handles_bom_missing_fields_and_invalid_assets() {
        let profile = "\u{feff} Author \r\n contact@example.invalid \r\n";
        let author = AboutAuthor::from_assets(profile.as_bytes(), b"invalid image").unwrap();
        assert_eq!(author.name, "Author");
        assert_eq!(author.email, Some("contact@example.invalid"));
        assert!(author.avatar.is_none());

        let author = AboutAuthor::from_assets(b"Author\n", b"").unwrap();
        assert!(author.email.is_none());
        for invalid in [b"".as_slice(), b"\xff", b" \ncontact@example.invalid"] {
            assert!(AboutAuthor::from_assets(invalid, b"").is_none());
        }
    }
}
