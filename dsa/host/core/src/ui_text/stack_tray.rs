//! The words of DSA's own icon in the notification area: its tooltip and the menu's first
//! line, which name the state Android is in, its menu items ([Stop all], [Start] and [Open
//! settings]) and the question asked before [Stop all] closes open app windows, in each of the
//! languages the interface is shown in.

use crate::ui_language::UiLanguage;

/// The product's name, which leads the tooltip. It is a name, so it is not translated.
pub const PRODUCT: &str = "Desktop Subsystem for Android";

/// The icon's words in one language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StackTrayWords {
    /// The menu item that closes every app window, shuts Android down and ends the window
    /// manager and the renderer.
    pub stop_all: &'static str,
    /// The menu item that brings them back.
    pub start: &'static str,
    /// The menu item that opens the settings app.
    pub open_settings: &'static str,
    /// The check item that says, and turns on or off, whether Android starts when the user
    /// signs in.
    pub start_at_sign_in: &'static str,
    pub stopped: &'static str,
    pub starting: &'static str,
    pub active: &'static str,
    pub dozing: &'static str,
    pub frozen: &'static str,
    pub stalled: &'static str,
    pub stopping: &'static str,
    /// The state while the service cannot be reached.
    pub unreachable: &'static str,
    /// The question's heading.
    pub ask_title: &'static str,
    /// The question's body, with `{count}`, the number of open app windows.
    pub ask_body: &'static str,
    pub cancel: &'static str,
}

/// The icon's words in `language`.
pub fn stack_tray_words(language: UiLanguage) -> StackTrayWords {
    #[allow(clippy::too_many_arguments)]
    let words =
        |stop_all,
         start,
         [stopped, starting, active, dozing, frozen, stalled, stopping, unreachable]: [&'static str;
             8],
         ask_title,
         ask_body,
         cancel| StackTrayWords {
            stop_all,
            start,
            open_settings: "",
            start_at_sign_in: "",
            stopped,
            starting,
            active,
            dozing,
            frozen,
            stalled,
            stopping,
            unreachable,
            ask_title,
            ask_body,
            cancel,
        };
    let chosen = match language {
        UiLanguage::English => words(
            "Stop all",
            "Start",
            [
                "Stopped",
                "Starting",
                "Running",
                "Idle",
                "Frozen",
                "Not responding",
                "Stopping",
                "The service cannot be reached",
            ],
            "Stop all?",
            "Every open app window ({count}) closes, and Android shuts down.",
            "Cancel",
        ),
        UiLanguage::Korean => words(
            "전체 종료",
            "시작",
            [
                "꺼짐",
                "시작하는 중",
                "실행 중",
                "대기 중",
                "일시 중지됨",
                "응답 없음",
                "끄는 중",
                "서비스에 연결할 수 없음",
            ],
            "전체 종료할까요?",
            "열린 앱 창 {count}개가 모두 닫히고 Android가 꺼집니다.",
            "취소",
        ),
        UiLanguage::Japanese => words(
            "すべて終了",
            "開始",
            [
                "停止済み",
                "起動しています",
                "実行中",
                "待機中",
                "一時停止中",
                "応答なし",
                "停止しています",
                "サービスに接続できません",
            ],
            "すべて終了しますか?",
            "開いているアプリ ウィンドウ ({count} 個) がすべて閉じ、Android が終了します。",
            "キャンセル",
        ),
        UiLanguage::ChineseSimplified => words(
            "全部退出",
            "启动",
            [
                "已停止",
                "正在启动",
                "正在运行",
                "空闲",
                "已冻结",
                "无响应",
                "正在停止",
                "无法连接到服务",
            ],
            "要全部退出吗?",
            "所有打开的应用窗口 ({count} 个) 都将关闭，Android 将关机。",
            "取消",
        ),
        UiLanguage::ChineseTraditional => words(
            "全部結束",
            "啟動",
            [
                "已停止",
                "正在啟動",
                "執行中",
                "閒置",
                "已凍結",
                "沒有回應",
                "正在停止",
                "無法連線到服務",
            ],
            "要全部結束嗎?",
            "所有開啟的應用程式視窗 ({count} 個) 都會關閉，Android 將會關機。",
            "取消",
        ),
        UiLanguage::Spanish => words(
            "Detener todo",
            "Iniciar",
            [
                "Detenido",
                "Iniciando",
                "En ejecución",
                "Inactivo",
                "Congelado",
                "No responde",
                "Deteniéndose",
                "No se puede conectar con el servicio",
            ],
            "¿Detener todo?",
            "Se cerrarán todas las ventanas de aplicaciones abiertas ({count}) y Android se apagará.",
            "Cancelar",
        ),
        UiLanguage::French => words(
            "Tout arrêter",
            "Démarrer",
            [
                "Arrêté",
                "Démarrage",
                "En cours d'exécution",
                "Inactif",
                "Figé",
                "Ne répond pas",
                "Arrêt en cours",
                "Service inaccessible",
            ],
            "Tout arrêter\u{a0}?",
            "Toutes les fenêtres d'applications ouvertes ({count}) vont se fermer et Android va s'éteindre.",
            "Annuler",
        ),
        UiLanguage::German => words(
            "Alles beenden",
            "Starten",
            [
                "Beendet",
                "Wird gestartet",
                "Wird ausgeführt",
                "Leerlauf",
                "Eingefroren",
                "Reagiert nicht",
                "Wird beendet",
                "Dienst nicht erreichbar",
            ],
            "Alles beenden?",
            "Alle geöffneten App-Fenster ({count}) werden geschlossen, und Android wird heruntergefahren.",
            "Abbrechen",
        ),
        UiLanguage::PortugueseBrazil => words(
            "Encerrar tudo",
            "Iniciar",
            [
                "Parado",
                "Iniciando",
                "Em execução",
                "Ocioso",
                "Congelado",
                "Não está respondendo",
                "Parando",
                "Não foi possível conectar ao serviço",
            ],
            "Encerrar tudo?",
            "Todas as janelas de aplicativos abertas ({count}) serão fechadas, e o Android será desligado.",
            "Cancelar",
        ),
        UiLanguage::Russian => words(
            "Завершить всё",
            "Запустить",
            [
                "Остановлен",
                "Запуск",
                "Работает",
                "Бездействие",
                "Заморожен",
                "Не отвечает",
                "Остановка",
                "Служба недоступна",
            ],
            "Завершить всё?",
            "Все открытые окна приложений ({count}) закроются, и Android завершит работу.",
            "Отмена",
        ),
        UiLanguage::Italian => words(
            "Chiudi tutto",
            "Avvia",
            [
                "Arrestato",
                "Avvio in corso",
                "In esecuzione",
                "Inattivo",
                "Congelato",
                "Non risponde",
                "Arresto in corso",
                "Servizio non raggiungibile",
            ],
            "Chiudere tutto?",
            "Tutte le finestre delle app aperte ({count}) verranno chiuse e Android verrà spento.",
            "Annulla",
        ),
        UiLanguage::Vietnamese => words(
            "Thoát tất cả",
            "Khởi động",
            [
                "Đã dừng",
                "Đang khởi động",
                "Đang chạy",
                "Nhàn rỗi",
                "Đã đóng băng",
                "Không phản hồi",
                "Đang dừng",
                "Không kết nối được với dịch vụ",
            ],
            "Thoát tất cả?",
            "Mọi cửa sổ ứng dụng đang mở ({count}) sẽ đóng và Android sẽ tắt.",
            "Hủy",
        ),
        UiLanguage::Indonesian => words(
            "Hentikan semua",
            "Mulai",
            [
                "Berhenti",
                "Memulai",
                "Berjalan",
                "Diam",
                "Dibekukan",
                "Tidak merespons",
                "Menghentikan",
                "Layanan tidak dapat dijangkau",
            ],
            "Hentikan semua?",
            "Semua jendela aplikasi yang terbuka ({count}) akan ditutup, dan Android akan dimatikan.",
            "Batal",
        ),
        UiLanguage::Turkish => words(
            "Tümünü kapat",
            "Başlat",
            [
                "Durduruldu",
                "Başlatılıyor",
                "Çalışıyor",
                "Boşta",
                "Donduruldu",
                "Yanıt vermiyor",
                "Durduruluyor",
                "Hizmete ulaşılamıyor",
            ],
            "Tümünü kapat?",
            "Açık uygulama pencerelerinin tümü ({count}) kapanacak ve Android kapatılacak.",
            "İptal",
        ),
    };
    StackTrayWords {
        open_settings: open_settings(language),
        start_at_sign_in: start_at_sign_in(language),
        ..chosen
    }
}

/// The menu item that opens DSA's settings app, as the settings app's own words have it.
fn open_settings(language: UiLanguage) -> &'static str {
    match language {
        UiLanguage::English => "Open DSA Settings…",
        UiLanguage::Korean => "DSA 설정 열기…",
        UiLanguage::Japanese => "DSA Settings を開く…",
        UiLanguage::ChineseSimplified => "打开 DSA Settings…",
        UiLanguage::ChineseTraditional => "打開 DSA 設定…",
        UiLanguage::Spanish => "Abrir Ajustes de DSA…",
        UiLanguage::French => "Ouvrir DSA Settings…",
        UiLanguage::German => "DSA Settings öffnen …",
        UiLanguage::PortugueseBrazil => "Abrir Ajustes do DSA…",
        UiLanguage::Russian => "Открыть Настройки DSA…",
        UiLanguage::Italian => "Apri Impostazioni DSA…",
        UiLanguage::Vietnamese => "Mở Cài đặt DSA…",
        UiLanguage::Indonesian => "Buka Pengaturan DSA…",
        UiLanguage::Turkish => "DSA Ayarları'nı aç…",
    }
}

/// The check item that turns starting Android at sign-in on or off.
fn start_at_sign_in(language: UiLanguage) -> &'static str {
    match language {
        UiLanguage::English => "Start Android at sign-in",
        UiLanguage::Korean => "로그인할 때 Android 시작",
        UiLanguage::Japanese => "サインイン時に Android を開始",
        UiLanguage::ChineseSimplified => "登录时启动 Android",
        UiLanguage::ChineseTraditional => "登入時啟動 Android",
        UiLanguage::Spanish => "Iniciar Android al iniciar sesión",
        UiLanguage::French => "Démarrer Android à l'ouverture de session",
        UiLanguage::German => "Android bei der Anmeldung starten",
        UiLanguage::PortugueseBrazil => "Iniciar o Android ao entrar",
        UiLanguage::Russian => "Запускать Android при входе в систему",
        UiLanguage::Italian => "Avvia Android all'accesso",
        UiLanguage::Vietnamese => "Khởi động Android khi đăng nhập",
        UiLanguage::Indonesian => "Mulai Android saat masuk",
        UiLanguage::Turkish => "Oturum açılınca Android'i başlat",
    }
}
