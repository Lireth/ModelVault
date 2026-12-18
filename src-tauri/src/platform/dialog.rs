//! 原生系统对话框封装（对应旧 Electron `dialog.showOpenDialog` /
//! `showSaveDialog` / `showMessageBox` / `showErrorBox`）。
//!
//! 实现基于 Tauri 2 官方插件 `tauri-plugin-dialog`（Rust 侧直接调用，不向
//! 前端授予任何 dialog 插件权限）；所有异步入口使用 oneshot 通道，避免在
//! 主线程阻塞等待原生模态框关闭。

use std::path::PathBuf;

use tauri::{AppHandle, Manager, WebviewWindow};
use tauri_plugin_dialog::{
    DialogExt, FilePath, MessageDialogButtons, MessageDialogKind, MessageDialogResult,
};
use tokio::sync::oneshot;

/// 对话框调用结果：取消返回 `None`，选择成功返回路径列表。
pub type DialogPaths = Vec<PathBuf>;

fn file_path_to_pathbuf(path: FilePath) -> Option<PathBuf> {
    path.into_path().ok()
}

fn paths_from_files(files: Option<Vec<FilePath>>) -> DialogPaths {
    files
        .unwrap_or_default()
        .into_iter()
        .filter_map(file_path_to_pathbuf)
        .collect()
}

/// 打开目录选择对话框（`models:chooseFolder` / `models:chooseToolDir` /
/// `models:moveModelTo` 等旧链路共用）。
pub async fn pick_folder(
    app: &AppHandle,
    parent: Option<&WebviewWindow>,
    title: &str,
    default_dir: Option<&std::path::Path>,
) -> Option<PathBuf> {
    let (tx, rx) = oneshot::channel();
    let mut builder = app.dialog().file().set_title(title);
    if let Some(window) = parent {
        builder = builder.set_parent(window);
    }
    if let Some(dir) = default_dir {
        builder = builder.set_directory(dir);
    }
    builder.pick_folder(move |picked| {
        let _ = tx.send(picked.and_then(file_path_to_pathbuf));
    });
    rx.await.ok().flatten()
}

/// 打开文件选择对话框（多选/单选、扩展名过滤器）。
pub async fn pick_files(
    app: &AppHandle,
    parent: Option<&WebviewWindow>,
    title: &str,
    extensions: &[&str],
    multiple: bool,
    default_dir: Option<&std::path::Path>,
) -> DialogPaths {
    let (tx, rx) = oneshot::channel();
    let mut builder = app.dialog().file().set_title(title);
    if let Some(window) = parent {
        builder = builder.set_parent(window);
    }
    if let Some(dir) = default_dir {
        builder = builder.set_directory(dir);
    }
    if !extensions.is_empty() {
        builder = builder.add_filter("文件", extensions);
    }
    if multiple {
        builder.pick_files(move |picked| {
            let _ = tx.send(paths_from_files(picked));
        });
    } else {
        builder.pick_file(move |picked| {
            let _ = tx.send(picked.and_then(file_path_to_pathbuf).into_iter().collect());
        });
    }
    rx.await.unwrap_or_default()
}

/// 打开保存对话框（`models:exportModelList` / 备份导出 / 诊断包导出）。
pub async fn save_file(
    app: &AppHandle,
    parent: Option<&WebviewWindow>,
    title: &str,
    default_name: &str,
    filter_label: &str,
    extensions: &[&str],
) -> Option<PathBuf> {
    let (tx, rx) = oneshot::channel();
    let mut builder = app
        .dialog()
        .file()
        .set_title(title)
        .set_file_name(default_name);
    if let Some(window) = parent {
        builder = builder.set_parent(window);
    }
    if !extensions.is_empty() {
        builder = builder.add_filter(filter_label, extensions);
    }
    builder.save_file(move |picked| {
        let _ = tx.send(picked.and_then(file_path_to_pathbuf));
    });
    rx.await.ok().flatten()
}

/// 消息框按钮语义（与原 Electron 的 buttons/defaultId/cancelId 组合对应）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageButtons {
    Ok,
    Confirm {
        ok: String,
        cancel: String,
    },
    Triple {
        yes: String,
        no: String,
        cancel: String,
    },
}

/// 原生消息框（警告/确认/三选）。
/// 返回按下的按钮序号：0=第一个按钮（Ok/Yes/ok），1=第二个按钮（No），2=取消；
/// 无法识别的结果按取消处理（2）。
pub async fn show_message(
    app: &AppHandle,
    parent: Option<&WebviewWindow>,
    title: &str,
    message: &str,
    detail: Option<&str>,
    kind: MessageDialogKind,
    buttons: MessageButtons,
) -> usize {
    let (tx, rx) = oneshot::channel();
    let body = match detail {
        Some(extra) if !extra.is_empty() => format!("{message}\n\n{extra}"),
        _ => message.to_string(),
    };
    let mut builder = app.dialog().message(body).title(title).kind(kind);
    if let Some(window) = parent {
        builder = builder.parent(window);
    }
    let dialog_buttons = match &buttons {
        MessageButtons::Ok => MessageDialogButtons::Ok,
        MessageButtons::Confirm { ok, cancel } => {
            MessageDialogButtons::OkCancelCustom(ok.clone(), cancel.clone())
        }
        MessageButtons::Triple { yes, no, cancel } => {
            MessageDialogButtons::YesNoCancelCustom(yes.clone(), no.clone(), cancel.clone())
        }
    };
    builder = builder.buttons(dialog_buttons);
    builder.show_with_result(move |result| {
        let _ = tx.send(result);
    });
    let result = rx.await.unwrap_or_default();
    map_message_result(&result, &buttons)
}

/// 将插件返回结果映射为按钮序号（与旧 Electron buttons 下标语义对齐）。
pub fn map_message_result(result: &MessageDialogResult, buttons: &MessageButtons) -> usize {
    match buttons {
        MessageButtons::Ok => 0,
        MessageButtons::Confirm { ok, .. } => match result {
            MessageDialogResult::Ok | MessageDialogResult::Yes => 0,
            MessageDialogResult::No => 1,
            MessageDialogResult::Cancel => 1,
            MessageDialogResult::Custom(label) if label == ok => 0,
            MessageDialogResult::Custom(_) => 1,
        },
        MessageButtons::Triple { yes, no, .. } => match result {
            MessageDialogResult::Ok | MessageDialogResult::Yes => 0,
            MessageDialogResult::No => 1,
            MessageDialogResult::Cancel => 2,
            MessageDialogResult::Custom(label) if label == yes => 0,
            MessageDialogResult::Custom(label) if label == no => 1,
            MessageDialogResult::Custom(_) => 2,
        },
    }
}

/// 当前 WebviewWindow 作为对话框父窗口（保持 Electron 的模态父子习惯）。
pub fn focused_main_window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window("main")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_message_results_to_button_indices() {
        let confirm = MessageButtons::Confirm {
            ok: "删除".into(),
            cancel: "取消".into(),
        };
        assert_eq!(map_message_result(&MessageDialogResult::Ok, &confirm), 0);
        assert_eq!(
            map_message_result(&MessageDialogResult::Custom("删除".into()), &confirm),
            0
        );
        assert_eq!(
            map_message_result(&MessageDialogResult::Custom("取消".into()), &confirm),
            1
        );
        assert_eq!(
            map_message_result(&MessageDialogResult::Cancel, &confirm),
            1
        );
        assert_eq!(
            map_message_result(&MessageDialogResult::Custom("未知".into()), &confirm),
            1
        );

        let triple = MessageButtons::Triple {
            yes: "脱敏导出".into(),
            no: "完整导出".into(),
            cancel: "取消".into(),
        };
        assert_eq!(map_message_result(&MessageDialogResult::Yes, &triple), 0);
        assert_eq!(map_message_result(&MessageDialogResult::No, &triple), 1);
        assert_eq!(
            map_message_result(&MessageDialogResult::Custom("取消".into()), &triple),
            2
        );
        assert_eq!(map_message_result(&MessageDialogResult::Cancel, &triple), 2);
        assert_eq!(
            map_message_result(&MessageDialogResult::Cancel, &MessageButtons::Ok),
            0
        );
    }
}
