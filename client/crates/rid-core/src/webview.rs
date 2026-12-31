//! The window is drawn by Microsoft Edge WebView2. Where that is missing, nothing of Rid can appear,
//! so this says why in a plain Windows message box.

use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{IDOK, MB_ICONWARNING, MB_OKCANCEL, MessageBoxW, SW_SHOWNORMAL};
use windows::core::{HSTRING, PCWSTR, w};

/// Microsoft's permanent link to the small installer of the Evergreen runtime.
const DOWNLOAD: PCWSTR = w!("https://go.microsoft.com/fwlink/p/?LinkId=2124703");

/// `language` is the one chosen in Preferences, `"auto"` or empty for Windows' own.
pub fn tell_missing(language: &str) {
    let language = match language {
        "" | "auto" => windows_language(),
        chosen => chosen,
    };
    let answer = unsafe { MessageBoxW(None, &HSTRING::from(text(language)), w!("Rid Uninstaller"), MB_OKCANCEL | MB_ICONWARNING) };
    if answer == IDOK {
        unsafe { ShellExecuteW(None, w!("open"), DOWNLOAD, None, None, SW_SHOWNORMAL) };
    }
}

fn windows_language() -> &'static str {
    // The low ten bits name the language, the rest the region.
    match unsafe { GetUserDefaultUILanguage() } & 0x3ff {
        0x04 => "zh",
        0x0a => "es",
        0x0c => "fr",
        0x11 => "ja",
        0x16 => "pt",
        0x19 => "ru",
        _ => "en",
    }
}

fn text(language: &str) -> &'static str {
    match language {
        "zh" => "RID 需要 Microsoft Edge WebView2 运行时，这台电脑上没有找到。\n\n点击“确定”打开微软的下载链接，安装后重新启动 RID。",
        "es" => "RID necesita Microsoft Edge WebView2 Runtime y no se ha encontrado en este equipo.\n\nPulsa Aceptar para descargarlo de Microsoft, instálalo y vuelve a abrir RID.",
        "fr" => "RID a besoin du runtime Microsoft Edge WebView2, introuvable sur cet ordinateur.\n\nCliquez sur OK pour le télécharger chez Microsoft, installez-le, puis relancez RID.",
        "ja" => "RID の実行には Microsoft Edge WebView2 ランタイムが必要ですが、このコンピューターには見つかりません。\n\n［OK］を押すと Microsoft からダウンロードします。インストール後に RID を起動し直してください。",
        "pt" => "O RID precisa do Microsoft Edge WebView2 Runtime, que não foi encontrado neste computador.\n\nClique em OK para baixá-lo da Microsoft, instale-o e abra o RID novamente.",
        "ru" => "Для работы RID нужна среда выполнения Microsoft Edge WebView2, но на этом компьютере она не найдена.\n\nНажмите «ОК», чтобы скачать её с сайта Microsoft, установите и запустите RID снова.",
        _ => "RID needs the Microsoft Edge WebView2 Runtime, which was not found on this computer.\n\nPress OK to download it from Microsoft, install it, then start RID again.",
    }
}
