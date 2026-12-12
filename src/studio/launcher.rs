//! Start screen after the original desktop launcher (`electron-launcher.html`):
//! single player, opening a project, hosting a room or joining one.
use super::layout::bold;
use super::widgets::{CssButton, Fill, Kind, rgb, select};
use super::*;
use egui::{Align, CornerRadius, Layout, UiBuilder};

/// How guests reach this computer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum HostMode {
    #[default]
    Cloudflare,
    Direct,
    Relay,
    Vpn,
    Porthole,
    Custom,
}

#[derive(Default)]
pub(super) struct LauncherState {
    pub join: bool,
    pub mode: HostMode,
    pub project_mode: usize,
    pub error: String,
    pub vpn: Option<(String, String)>,
    pub checked: bool,
    /// Porthole, Radmin VPN and Hamachi as found on this computer.
    pub tools: Option<crate::desktop::NetworkTools>,
}

type Copy3 = (&'static str, &'static str, &'static str);

fn text(lang: Locale, copy: Copy3) -> &'static str {
    lang.choose(copy)
}

const TAGLINE: Copy3 = ("Collaborative dubbing studio", "Совместная студия дубляжа", "Спільна студія дубляжу");
const SINGLE: Copy3 = ("New Single Player Project", "Новый одиночный проект", "Новий одиночний проєкт");
const CONTINUE: Copy3 = ("Continue: {title}", "Продолжить: {title}", "Продовжити: {title}");
const OPEN: Copy3 = ("Open Dubline Project", "Открыть проект Dubline", "Відкрити проєкт Dubline");
const OPEN_SINGLE: Copy3 = ("Open in Single Player", "Открыть в одиночку", "Відкрити самостійно");
const OPEN_MULTI: Copy3 = ("Open as Multiplayer host", "Открыть для совместной работы", "Відкрити для спільної роботи");
const CREATE: Copy3 = ("Create a room", "Создать комнату", "Створити кімнату");
const JOIN: Copy3 = ("Join as a guest", "Войти гостем", "Увійти гостем");
const HOST_LEAD: Copy3 = (
    "Choose how friends will reach this computer. You can change the method later without closing the room.",
    "Выберите, как друзья подключатся к этому компьютеру. Способ можно сменить позже, не закрывая комнату.",
    "Оберіть, як друзі підключаться до цього комп’ютера. Спосіб можна змінити пізніше, не закриваючи кімнату.",
);
const START: Copy3 = ("Start room", "Открыть комнату", "Відкрити кімнату");
const NICK: Copy3 = ("Your nickname", "Ваше имя", "Ваше ім’я");
const GUEST_TITLE: Copy3 = ("Connect to a friend", "Подключиться к другу", "Підключитися до друга");
const GUEST_LEAD: Copy3 = (
    "Paste the invitation and the room code sent by the host.",
    "Вставьте приглашение и код комнаты, которые прислал хост.",
    "Вставте запрошення й код кімнати, які надіслав хост.",
);
const ADDRESS: Copy3 = ("Room invitation", "Приглашение в комнату", "Запрошення до кімнати");
const CODE: Copy3 = ("Room code", "Код комнаты", "Код кімнати");
const GUEST_SECURITY: Copy3 = (
    "The invitation contains the host's public key. Everything you send and receive in the room is encrypted end to end.",
    "Приглашение содержит открытый ключ хоста. Всё, что вы отправляете и получаете в комнате, шифруется сквозным шифрованием.",
    "Запрошення містить відкритий ключ хоста. Усе, що ви надсилаєте й отримуєте в кімнаті, шифрується наскрізним шифруванням.",
);
const JOIN_BUTTON: Copy3 = ("Open room", "Открыть комнату", "Відкрити кімнату");
const AUTHOR: Copy3 = ("by dmbai009", "автор: dmbai009", "автор: dmbai009");
const BUILT_IN: Copy3 = ("Built in", "Встроено", "Вбудовано");
const ADVANCED: Copy3 = ("For advanced users", "Для опытных пользователей", "Для досвідчених користувачів");
const RUNNING: Copy3 = ("Running · {ip}", "Запущено · {ip}", "Запущено · {ip}");
const NOT_FOUND: Copy3 = ("No VPN address", "Нет VPN-адреса", "Немає VPN-адреси");
const AUTOMATIC: Copy3 = ("Built in", "Встроено", "Вбудовано");
const TOOL_RUNNING: Copy3 = ("Running", "Запущено", "Запущено");
const TOOL_STOPPED: Copy3 = ("Not running", "Не запущено", "Не запущено");
const TOOL_MISSING: Copy3 = ("Not found", "Не найдено", "Не знайдено");
const TOOL_CHECKING: Copy3 = ("Checking…", "Проверка…", "Перевірка…");
const TOOL_OPEN: Copy3 = ("Open / install", "Открыть / установить", "Відкрити / встановити");
const OPEN_RADMIN: Copy3 = ("Open Radmin", "Открыть Radmin", "Відкрити Radmin");
const OPEN_HAMACHI: Copy3 = ("Open Hamachi", "Открыть Hamachi", "Відкрити Hamachi");

struct ModeCopy {
    title: Copy3,
    short: Copy3,
    heading: Copy3,
    body: Copy3,
    steps: Copy3,
}

fn mode_copy(mode: HostMode) -> ModeCopy {
    match mode {
        HostMode::Cloudflare => ModeCopy {
            title: ("Cloudflare", "Cloudflare", "Cloudflare"),
            short: (
                "Automatic public HTTPS link. Recommended.",
                "Автоматическая публичная HTTPS-ссылка. Рекомендуется.",
                "Автоматичне публічне HTTPS-посилання. Рекомендовано.",
            ),
            heading: ("Automatic Cloudflare tunnel", "Автоматический туннель Cloudflare", "Автоматичний тунель Cloudflare"),
            body: (
                "Dubline creates a secure public link automatically. This is the easiest option, but Cloudflare may be unavailable for some networks or regions.",
                "Dubline сам создаёт безопасную публичную ссылку. Это самый простой способ, но Cloudflare может быть недоступен в некоторых сетях или регионах.",
                "Dubline сам створює безпечне публічне посилання. Це найпростіший спосіб, але Cloudflare може бути недоступний у деяких мережах або регіонах.",
            ),
            steps: (
                "No other app is required.|Wait for the invitation indicator inside the room.|If the check fails, switch to one of the alternatives.",
                "Дополнительные программы не нужны.|Дождитесь индикатора готовности приглашения внутри комнаты.|Если проверка не пройдёт, переключитесь на один из запасных способов.",
                "Додаткові програми не потрібні.|Дочекайтеся індикатора готовності запрошення у кімнаті.|Якщо перевірка не пройде, перемкніться на один із запасних способів.",
            ),
        },
        HostMode::Direct => ModeCopy {
            title: ("Local network", "Локальная сеть", "Локальна мережа"),
            short: ("LAN, Wi-Fi or forwarded port.", "LAN, Wi-Fi или проброшенный порт.", "LAN, Wi-Fi або прокинутий порт."),
            heading: ("Direct connection", "Прямое подключение", "Пряме підключення"),
            body: (
                "Guests connect straight to this computer. It works on the same network, or from the internet when the room port is forwarded on your router.",
                "Гости подключаются напрямую к этому компьютеру. Работает в одной сети или из интернета, если порт комнаты проброшен на роутере.",
                "Гості підключаються безпосередньо до цього комп’ютера. Працює в одній мережі або з інтернету, якщо порт кімнати прокинуто на роутері.",
            ),
            steps: (
                "Start the room.|Copy the invitation from the Invitation menu.|Send it together with the room code; guests open it in Dubline 2.",
                "Откройте комнату.|Скопируйте приглашение из меню «Приглашение».|Отправьте его вместе с кодом комнаты; гости открывают его в Dubline 2.",
                "Відкрийте кімнату.|Скопіюйте запрошення з меню «Запрошення».|Надішліть його разом із кодом кімнати; гості відкривають його в Dubline 2.",
            ),
        },
        HostMode::Relay => ModeCopy {
            title: ("Internet relay", "Интернет-ретранслятор", "Інтернет-ретранслятор"),
            short: ("Through a dubline-relay server.", "Через сервер dubline-relay.", "Через сервер dubline-relay."),
            heading: ("Connection through a relay", "Подключение через ретранслятор", "Підключення через ретранслятор"),
            body: (
                "Host and guests make outbound connections to a relay, so no port forwarding is needed. The relay only forwards encrypted room traffic.",
                "Хост и гости сами подключаются к ретранслятору, проброс портов не нужен. Ретранслятор только пересылает зашифрованный трафик комнаты.",
                "Хост і гості самі підключаються до ретранслятора, прокидати порти не потрібно. Ретранслятор лише пересилає зашифрований трафік кімнати.",
            ),
            steps: (
                "Run dubline-relay on a reachable machine, or ask for a relay address.|After starting the room, enter host:port in Invitation → Relay.|Send the relay invitation together with the room code.",
                "Запустите dubline-relay на доступной машине или возьмите адрес ретранслятора.|После запуска комнаты укажите хост:порт в «Приглашение» → «Ретранслятор».|Отправьте приглашение ретранслятора вместе с кодом комнаты.",
                "Запустіть dubline-relay на доступній машині або візьміть адресу ретранслятора.|Після запуску кімнати вкажіть хост:порт у «Запрошення» → «Ретранслятор».|Надішліть запрошення ретранслятора разом із кодом кімнати.",
            ),
        },
        HostMode::Vpn => ModeCopy {
            title: ("VPN", "VPN", "VPN"),
            short: ("Radmin VPN or Hamachi.", "Radmin VPN или Hamachi.", "Radmin VPN або Hamachi."),
            heading: ("VPN through Radmin or Hamachi", "VPN через Radmin или Hamachi", "VPN через Radmin або Hamachi"),
            body: (
                "Choose either VPN client and have everyone join the same private network. The invitation uses this computer's VPN address.",
                "Выберите любой VPN-клиент и войдите с друзьями в одну приватную сеть. Приглашение использует VPN-адрес этого компьютера.",
                "Оберіть будь-який VPN-клієнт і увійдіть із друзями в одну приватну мережу. Запрошення використовує VPN-адресу цього комп’ютера.",
            ),
            steps: (
                "Open Radmin VPN or Hamachi and create a shared network.|When Dubline detects an active VPN address, copy the invitation from the room.|Friends open Dubline 2 → Join as a guest and paste the invitation and code.",
                "Откройте Radmin VPN или Hamachi и создайте общую сеть.|Когда Dubline определит активный VPN-адрес, скопируйте приглашение из комнаты.|Друзья открывают Dubline 2 → «Войти гостем» и вставляют приглашение и код.",
                "Відкрийте Radmin VPN або Hamachi та створіть спільну мережу.|Коли Dubline визначить активну VPN-адресу, скопіюйте запрошення з кімнати.|Друзі відкривають Dubline 2 → «Увійти гостем» і вставляють запрошення та код.",
            ),
        },
        HostMode::Porthole => ModeCopy {
            title: ("Porthole", "Porthole", "Porthole"),
            short: ("Simple Steam port sharing.", "Простой проброс порта через Steam.", "Просте перенаправлення порту через Steam."),
            heading: ("Porthole through Steam", "Porthole через Steam", "Porthole через Steam"),
            body: (
                "A convenient fallback: host and guests install the free Porthole app in Steam, which forwards the room port between lobby members.",
                "Удобный запасной вариант: хост и гости устанавливают бесплатный Porthole в Steam, который пробрасывает порт комнаты между участниками лобби.",
                "Зручний запасний варіант: хост і гості встановлюють безкоштовний Porthole у Steam, який прокидає порт кімнати між учасниками лобі.",
            ),
            steps: (
                "Open Porthole and create a lobby.|After starting the room, enter the TCP port shown in Invitation → Custom tunnel.|Friends join the lobby and use an invitation with 127.0.0.1 and that port.",
                "Откройте Porthole и создайте лобби.|После запуска комнаты введите TCP-порт из «Приглашение» → «Свой туннель».|Друзья входят в лобби и используют приглашение с 127.0.0.1 и этим портом.",
                "Відкрийте Porthole і створіть лобі.|Після запуску кімнати введіть TCP-порт із «Запрошення» → «Власний тунель».|Друзі входять у лобі й використовують запрошення з 127.0.0.1 та цим портом.",
            ),
        },
        HostMode::Custom => ModeCopy {
            title: ("Custom tunnel", "Свой туннель", "Власний тунель"),
            short: ("A TCP tunnel you run yourself.", "TCP-туннель, который вы запускаете сами.", "TCP-тунель, який ви запускаєте самостійно."),
            heading: ("Use your own TCP tunnel", "Подключение через свой TCP-туннель", "Підключення через власний TCP-тунель"),
            body: (
                "For advanced users who need an alternative to the built-in methods. Dubline does not launch or download tunnel software.",
                "Для опытных пользователей, которым не подходят остальные способы. Dubline не запускает и не скачивает программы для туннеля.",
                "Для досвідчених користувачів, яким не підходять інші способи. Dubline не запускає й не завантажує програми для тунелю.",
            ),
            steps: (
                "Install and start your chosen TCP tunnel.|Forward it to 127.0.0.1 and the room port shown in Invitation → Custom tunnel.|Send the public endpoint invitation together with the room code.",
                "Установите и запустите выбранный TCP-туннель.|Направьте его на 127.0.0.1 и порт комнаты из «Приглашение» → «Свой туннель».|Отправьте приглашение с публичным адресом вместе с кодом комнаты.",
                "Установіть і запустіть обраний TCP-тунель.|Спрямуйте його на 127.0.0.1 та порт кімнати з «Запрошення» → «Власний тунель».|Надішліть запрошення з публічною адресою разом із кодом кімнати.",
            ),
        },
    }
}

/// Finds an active Radmin VPN (26.0.0.0/8) or Hamachi (25.0.0.0/8) address.
pub(super) fn detect_vpn() -> Option<(String, String)> {
    for (name, probe) in [("Radmin VPN", "26.0.0.1:9"), ("Hamachi", "25.0.0.1:9")] {
        let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
        if socket.connect(probe).is_ok()
            && let Ok(local) = socket.local_addr()
            && local.ip().to_string().starts_with(&probe[..3])
        {
            return Some((name.to_owned(), local.ip().to_string()));
        }
    }
    None
}

impl Studio {
    pub(super) fn launcher(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0, palette.bg);
        widgets::body_glow(ui, rect, palette.glow);
        if !self.launch.checked {
            self.launch.checked = true;
            self.launch.vpn = detect_vpn();
            self.detect_tools();
        }
        let width = (rect.width() - 48.0).min(1000.0);
        let column = Rect::from_min_size(Pos2::new(rect.center().x - width / 2.0, rect.top()), Vec2::new(width, rect.height()));
        let mut content = ui.new_child(UiBuilder::new().max_rect(column).layout(Layout::top_down(Align::Min)));
        egui::ScrollArea::vertical().auto_shrink([false; 2]).show(&mut content, |ui| {
            ui.set_max_width(width);
            ui.add_space(28.0);
            ui.spacing_mut().item_spacing.y = 14.0;
            // Brand and language.
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                if let Some(logo) = &self.logo {
                    ui.add(egui::Image::new((logo.id(), Vec2::splat(52.0))).corner_radius(12));
                }
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(RichText::new("Dubline").font(bold(27.0)).color(palette.text));
                    ui.label(RichText::new(text(lang, TAGLINE)).size(14.0).color(palette.secondary));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let names = vec!["English".to_owned(), "Русский".to_owned(), "Українська".to_owned()];
                    let current = match lang {
                        Locale::English => 0,
                        Locale::Russian => 1,
                        Locale::Ukrainian => 2,
                    };
                    if let Some(index) = select(ui, "launcher-language", "Language", current, &names, Some(130.0)) {
                        self.prefs.locale = [Locale::English, Locale::Russian, Locale::Ukrainian][index];
                        let _ = self.save_prefs();
                    }
                });
            });
            // Project entry.
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(12.0, 8.0);
                let has_scene = self.info.is_some() || !self.scene.lines.is_empty();
                if has_scene
                    && ui
                        .add(primary(lang.choose(CONTINUE).replace("{title}", &header::truncate_chars(&self.scene.title, 28))))
                        .clicked()
                {
                    self.launch_single(false);
                }
                let single = CssButton::new(if has_scene { Kind::Outline } else { Kind::Accent }, text(lang, SINGLE)).padding(18.0, 10.0).size(14.0);
                if ui.add(single).clicked() {
                    self.launch_single(true);
                }
                if ui.add(CssButton::new(Kind::Outline, text(lang, OPEN)).padding(15.0, 10.0).size(14.0)).clicked() {
                    self.launch_project();
                }
                let modes = vec![text(lang, OPEN_SINGLE).to_owned(), text(lang, OPEN_MULTI).to_owned()];
                if let Some(index) = select(ui, "launcher-project-mode", "Project mode", self.launch.project_mode, &modes, None) {
                    self.launch.project_mode = index;
                }
            });
            if !self.launch.error.is_empty() {
                ui.label(RichText::new(&self.launch.error).size(13.0).color(rgb(0xfb7185)));
            }
            // Storage folder.
            card(ui, &palette, |ui| {
                ui.label(RichText::new(lang.tr("storage.title")).font(bold(18.0)).color(palette.text));
                ui.add(egui::Label::new(RichText::new(lang.tr("storage.help")).size(13.0).color(palette.secondary)).wrap());
                ui.add(egui::Label::new(RichText::new(self.store.root().display().to_string()).size(13.0).color(palette.text)).wrap());
                if let Some(problem) = &self.storage_problem {
                    ui.add(egui::Label::new(RichText::new(lang.tf("storage.error.unavailable", &[("message", problem)])).size(13.0).color(palette.danger)).wrap());
                }
                if ui
                    .add_enabled(!self.workspace_moving, CssButton::new(Kind::Outline, lang.tr("storage.change")).padding(15.0, 9.0).size(13.0))
                    .clicked()
                {
                    self.choose_workspace();
                }
            });
            // Create / join switcher.
            let switch_rect = ui.available_rect_before_wrap();
            egui::Frame::new()
                .fill(rgb(0x101016).gamma_multiply(if palette.light { 0.0 } else { 1.0 }))
                .stroke(Stroke::new(1.0, palette.border))
                .corner_radius(12)
                .inner_margin(5)
                .show(ui, |ui| {
                    ui.set_width(switch_rect.width() - 12.0);
                    ui.columns(2, |columns| {
                        for (index, (copy, join)) in [(CREATE, false), (JOIN, true)].into_iter().enumerate() {
                            let active = self.launch.join == join;
                            let mut button = CssButton::new(Kind::Outline, text(lang, copy)).padding(15.0, 10.0).size(14.0).radius(9.0).full_width();
                            if active {
                                button = button.fill(Fill::Solid(palette.accent)).stroke(palette.accent).color(Color32::WHITE);
                            }
                            if columns[index].add(button).clicked() {
                                self.launch.join = join;
                            }
                        }
                    });
                });
            ui.horizontal(|ui| {
                ui.label(RichText::new(text(lang, NICK)).size(13.0).color(palette.secondary));
                ui.add_sized([200.0, 32.0], egui::TextEdit::singleline(&mut self.prefs.name).char_limit(16).margin(Vec2::new(10.0, 7.0)));
            });
            if self.launch.join {
                self.launcher_join(ui);
            } else {
                self.launcher_host(ui);
            }
            ui.add_space(8.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new(format!(
                        "Dubline {} · {} · DubLine Source License 1.0",
                        env!("CARGO_PKG_VERSION"),
                        text(lang, AUTHOR)
                    ))
                    .size(11.0)
                    .color(palette.secondary),
                );
            });
            ui.add_space(20.0);
        });
    }

    fn launcher_host(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        ui.label(RichText::new(text(lang, HOST_LEAD)).size(14.0).color(palette.secondary));
        let modes = [HostMode::Cloudflare, HostMode::Direct, HostMode::Relay, HostMode::Vpn, HostMode::Porthole, HostMode::Custom];
        ui.spacing_mut().item_spacing.y = 10.0;
        let total = ui.available_width();
        let columns = if total > 850.0 { 6 } else if total > 480.0 { 3 } else { 1 };
        let width = (total - 10.0 * (columns as f32 - 1.0)) / columns as f32;
        for row in modes.chunks(columns) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let inner_width = width - 28.0;
                let mut cards = Vec::new();
                for &mode in row {
                    let copy = mode_copy(mode);
                    let (badge, color) = match mode {
                        HostMode::Direct | HostMode::Relay => (text(lang, BUILT_IN).to_owned(), rgb(0x34d399)),
                        HostMode::Cloudflare => {
                            if crate::tunnel::cloudflared().is_some() {
                                (text(lang, AUTOMATIC).to_owned(), rgb(0x34d399))
                            } else {
                                (text(lang, TOOL_MISSING).to_owned(), rgb(0xfb7185))
                            }
                        }
                        HostMode::Vpn => match &self.launch.vpn {
                            Some((name, ip)) => (format!("{name} · {}", text(lang, RUNNING).replace("{ip}", ip)), rgb(0x34d399)),
                            None => tool_badge(
                                lang,
                                self.launch.tools.map(|tools| crate::desktop::Tool {
                                    installed: tools.radmin.installed || tools.hamachi.installed,
                                    running: false,
                                }),
                            ),
                        },
                        HostMode::Porthole => tool_badge(lang, self.launch.tools.map(|tools| tools.porthole)),
                        HostMode::Custom => (text(lang, ADVANCED).to_owned(), palette.secondary),
                    };
                    let painter = ui.painter();
                    let title = painter.layout(text(lang, copy.title).to_owned(), bold(15.0), palette.text, inner_width);
                    let short = painter.layout(text(lang, copy.short).to_owned(), FontId::proportional(12.0), palette.secondary, inner_width);
                    let badge = painter.layout(badge, bold(11.0), color, inner_width);
                    cards.push((mode, copy, title, short, badge, color));
                }
                // Every card of a row is as tall as its longest text, so the badge never covers it.
                let height = cards
                    .iter()
                    .map(|(_, _, title, short, badge, _)| title.size().y + 5.0 + short.size().y + 8.0 + badge.size().y + 28.0)
                    .fold(122.0, f32::max);
                for (mode, copy, title, short, badge, color) in cards {
                    let active = self.launch.mode == mode;
                    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
                    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, active, text(lang, copy.title)));
                    let fill = if active { if palette.light { palette.accent_soft } else { rgb(0x211934) } } else { palette.raised };
                    let stroke = if active { palette.accent_text } else if response.hovered() { palette.border_strong } else { palette.border };
                    ui.painter().rect(rect, CornerRadius::same(9), fill, Stroke::new(if active { 2.0 } else { 1.0 }, stroke), egui::StrokeKind::Inside);
                    let inner = rect.shrink(14.0);
                    let painter = ui.painter().with_clip_rect(inner);
                    let title_h = title.size().y;
                    painter.galley(inner.min, title, palette.text);
                    painter.galley(inner.min + Vec2::new(0.0, title_h + 5.0), short, palette.secondary);
                    painter.galley(Pos2::new(inner.left(), inner.bottom() - badge.size().y), badge, color);
                    super::widgets::focus_ring(ui, &response, rect, 9.0);
                    if response.clicked() {
                        self.launch.mode = mode;
                    }
                }
            });
        }
        let copy = mode_copy(self.launch.mode);
        card(ui, &palette, |ui| {
            ui.label(RichText::new(text(lang, copy.heading)).font(bold(18.0)).color(palette.text));
            ui.add(egui::Label::new(RichText::new(text(lang, copy.body)).size(13.0).color(palette.secondary)).wrap());
            for (index, step) in text(lang, copy.steps).split('|').enumerate() {
                ui.add(egui::Label::new(RichText::new(format!("{}. {step}", index + 1)).size(13.0).color(palette.text)).wrap());
            }
            let tools: &[(&str, Copy3)] = match self.launch.mode {
                HostMode::Cloudflare if crate::tunnel::cloudflared().is_none() => &[("cloudflared", TOOL_OPEN)],
                HostMode::Vpn => &[("radmin", OPEN_RADMIN), ("hamachi", OPEN_HAMACHI)],
                HostMode::Porthole => &[("porthole", TOOL_OPEN)],
                _ => &[],
            };
            if !tools.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    for (tool, label) in tools {
                        if ui.add(CssButton::new(Kind::Outline, text(lang, *label))).clicked() {
                            crate::desktop::open_tool(tool);
                        }
                    }
                    if ui.add(CssButton::new(Kind::Outline, lang.choose(("Check again", "Проверить снова", "Перевірити знову")))).clicked() {
                        self.launch.vpn = detect_vpn();
                        self.detect_tools();
                    }
                });
            }
        });
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled(
                        self.task.is_none() && model::nickname(&self.prefs.name),
                        primary(text(lang, START).to_owned()),
                    )
                    .clicked()
                {
                    self.launch_host();
                }
            });
        });
    }

    fn launcher_join(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let palette = self.prefs.theme.palette();
        card(ui, &palette, |ui| {
            ui.set_max_width(700.0);
            ui.label(RichText::new(text(lang, GUEST_TITLE)).font(bold(18.0)).color(palette.text));
            ui.label(RichText::new(text(lang, GUEST_LEAD)).size(14.0).color(palette.secondary));
            ui.label(RichText::new(text(lang, ADDRESS)).font(bold(14.0)).color(palette.text));
            ui.add_sized(
                [ui.available_width(), 40.0],
                egui::TextEdit::singleline(&mut self.invite_input)
                    .hint_text("192.168.1.20:27850#…")
                    .margin(Vec2::new(12.0, 11.0)),
            );
            ui.label(RichText::new(text(lang, CODE)).font(bold(14.0)).color(palette.text));
            ui.add_sized(
                [ui.available_width(), 40.0],
                egui::TextEdit::singleline(&mut self.invite_code).password(true).margin(Vec2::new(12.0, 11.0)),
            );
            egui::Frame::new()
                .fill(if palette.light { palette.warning_soft } else { rgb(0x211b12) })
                .corner_radius(9)
                .inner_margin(egui::Margin::symmetric(13, 11))
                .show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(text(lang, GUEST_SECURITY)).size(13.0).color(if palette.light { palette.warning_text } else { rgb(0xf6d989) })).wrap());
                });
            let ready = !self.invite_input.trim().is_empty() && !self.invite_code.trim().is_empty() && model::nickname(&self.prefs.name);
            if ui.add_enabled(ready && self.task.is_none(), primary(text(lang, JOIN_BUTTON).to_owned())).clicked() {
                self.launch.error.clear();
                self.join_room();
            }
        });
    }

    fn launch_single(&mut self, fresh: bool) {
        if fresh {
            let scene = Scene::new(self.prefs.locale.t("Untitled scene").into());
            if let Err(error) = self.switch_document(Uuid::new_v4().to_string(), scene, Vec::new()) {
                self.launch.error = format!("{error:#}");
                return;
            }
            self.selected.clear();
            self.draft = None;
        }
        self.launching = false;
    }

    fn launch_project(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Dubline", &["dubline", "zip", "mp4", "mkv", "webm"])
            .pick_file()
        else {
            return;
        };
        self.launch_after_open = self.launch.project_mode == 1;
        self.open_path(path);
        self.launching = false;
    }

    fn launch_host(&mut self) {
        self.launch.error.clear();
        if self.start_host() {
            self.dialogs.connection_for(self.launch.mode, self.launch.vpn.as_ref().map(|(_, ip)| ip.clone()));
            if self.launch.mode == HostMode::Cloudflare {
                self.start_tunnel();
            }
            self.launching = false;
        } else {
            self.launch.error = self.status.clone();
        }
    }
}

fn primary(label: String) -> CssButton {
    CssButton::new(Kind::Accent, label).padding(22.0, 11.0).font(bold(14.0)).radius(9.0)
}

fn card(ui: &mut Ui, palette: &Palette, body: impl FnOnce(&mut Ui)) {
    let width = ui.available_width();
    egui::Frame::new()
        .fill(palette.panel)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(12)
        .inner_margin(egui::Margin::symmetric(18, 16))
        .show(ui, |ui| {
            ui.set_width(width - 36.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            body(ui);
        });
}

/// `toolBadge`: running, installed but stopped, or missing.
fn tool_badge(lang: Locale, tool: Option<crate::desktop::Tool>) -> (String, Color32) {
    match tool {
        None => (text(lang, TOOL_CHECKING).to_owned(), rgb(0x9ca3af)),
        Some(tool) if tool.running => (text(lang, TOOL_RUNNING).to_owned(), rgb(0x34d399)),
        Some(tool) if tool.installed => (text(lang, TOOL_STOPPED).to_owned(), rgb(0xfbbf24)),
        Some(_) => (text(lang, TOOL_MISSING).to_owned(), rgb(0xfb7185)),
    }
}

impl Studio {
    /// Looks for Porthole, Radmin VPN and Hamachi in the background.
    pub(super) fn detect_tools(&mut self) {
        let vpn = self.launch.vpn.clone();
        self.job(move || {
            let name = vpn.as_ref().map(|(name, _)| name.as_str()).unwrap_or_default();
            Event::Tools(crate::desktop::network_tools(name == "Radmin VPN", name == "Hamachi"))
        });
    }
}
