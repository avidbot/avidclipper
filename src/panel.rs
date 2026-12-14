use super::{mixer, tray};
use egui::*;
use std::{
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
static APPLIED: AtomicBool = AtomicBool::new(false);
const BG: Color32 = Color32::from_rgb(16, 18, 25);
const CARD: Color32 = Color32::from_rgb(26, 29, 39);
const EDGE: Color32 = Color32::from_rgb(49, 54, 70);
const LIGHT: Color32 = Color32::from_rgb(242, 244, 251);
const MUTED: Color32 = Color32::from_rgb(158, 166, 188);
const MINT: Color32 = Color32::from_rgb(97, 236, 193);
const ACTIVE: Color32 = Color32::from_rgb(29, 62, 58);
fn r(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::from_min_size(pos2(x, y), vec2(w, h))
}
fn box_at(ui: &Ui, rect: Rect, radius: u8, fill: Color32) {
    ui.painter().rect_filled(rect, radius, fill);
}
fn text(ui: &Ui, x: f32, y: f32, size: f32, c: Color32, t: &str) {
    ui.painter().text(
        pos2(x, y),
        Align2::LEFT_CENTER,
        t,
        FontId::proportional(size),
        c,
    );
}
fn button(ui: &mut Ui, rect: Rect, t: &str, selected: bool, primary: bool) -> bool {
    let response = ui
        .interact(
            rect,
            ui.id().with((rect.left() as i32, rect.top() as i32)),
            Sense::click(),
        )
        .on_hover_cursor(CursorIcon::PointingHand);
    let bg = if primary {
        MINT
    } else if selected {
        ACTIVE
    } else {
        Color32::from_rgb(38, 42, 55)
    };
    box_at(
        ui,
        rect,
        8,
        if response.hovered() {
            bg.gamma_multiply(1.18)
        } else {
            bg
        },
    );
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        t,
        FontId::proportional(15.),
        if primary {
            BG
        } else if selected {
            MINT
        } else {
            LIGHT
        },
    );
    response.clicked()
}
fn edit(ui: &mut Ui, rect: Rect, v: &mut String) {
    box_at(ui, rect, 7, BG);
    let response = ui.put(
        rect.shrink2(vec2(10., 7.)),
        TextEdit::singleline(v)
            .font(FontId::proportional(15.))
            .frame(false)
            .desired_width(rect.width() - 20.)
            .text_color(LIGHT),
    );
    ui.painter().rect_stroke(
        rect,
        7,
        Stroke::new(1., if response.has_focus() { MINT } else { EDGE }),
        StrokeKind::Inside,
    );
}
struct Panel {
    height: usize,
    quality: u32,
    audio: bool,
    seconds: String,
    fps: u32,
    key: String,
    dir: String,
    wgc: bool,
    levels: mixer::Levels,
    binding: bool,
    err: String,
    last: String,
    previous: [bool; 227],
}
impl Panel {
    fn new() -> Self {
        let (sec, fps, key) = tray::config();
        Self {
            height: tray::HEIGHT.load(Ordering::Acquire),
            quality: tray::QUALITY.load(Ordering::Acquire),
            audio: std::env::args().any(|a| a == "--audio"),
            seconds: sec.to_string(),
            fps,
            key,
            dir: tray::root().display().to_string(),
            wgc: tray::MONITOR_WGC.load(Ordering::Acquire),
            levels: *mixer::LEVELS.lock().unwrap(),
            binding: false,
            err: String::new(),
            last: std::env::args().nth(2).unwrap_or_default(),
            previous: [false; 227],
        }
    }
    fn save(&self) -> Result<(), String> {
        let sec = self
            .seconds
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|v| (2..=300).contains(v))
            .ok_or("Длина клипа — от 2 до 300 секунд")?;
        let dir = PathBuf::from(self.dir.trim().trim_matches('"'));
        if !dir.is_absolute() {
            return Err("Укажи полный путь к папке".into());
        }
        std::fs::create_dir_all(dir.join("Minecraft")).map_err(|e| e.to_string())?;
        let mix = self.levels.map(|v| v.to_string()).join(" ");
        let mode = if self.wgc { "WGC" } else { "DXGI" };
        let data = format!(
            "{sec}\r\n{}\r\n{}\r\n{}\r\n{mode}\r\n{mix}\r\n{}\r\n{}\r\n",
            self.key,
            self.fps,
            dir.display(),
            self.quality,
            self.height
        );
        std::fs::write(tray::settings_path(), data).map_err(|e| e.to_string())
    }
    fn listen(&mut self, ctx: &Context) {
        if !ctx.input(|i| i.focused) {
            self.binding = false;
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(10));
        for k in 4..=226 {
            let down = super::pressed(k);
            let was = std::mem::replace(&mut self.previous[k as usize], down);
            if !down || was {
                continue;
            }
            if k == 27 {
                self.binding = false;
                break;
            }
            if let Some(base) = super::key_name(k) {
                let mut v: Vec<_> = super::MODS
                    .iter()
                    .filter(|(_, code)| super::pressed(*code))
                    .map(|(s, _)| *s)
                    .collect();
                v.push(&base);
                self.key = v.join("+");
                self.binding = false;
                break;
            }
        }
    }
    fn recording(&mut self, ui: &mut Ui) {
        box_at(ui, r(226., 97., 544., 254.), 14, CARD);
        for (i, (title, sub)) in [
            ("Частота кадров", "Кадров в секунду"),
            ("Длина клипа", "От 2 до 300 секунд"),
            ("Сохранить клип", "Нажми, чтобы сменить бинд"),
            (
                "Метод захвата",
                if self.wgc {
                    "Возможна рамка Windows"
                } else {
                    "Без рамки · видны уведомления"
                },
            ),
        ]
        .iter()
        .enumerate()
        {
            let y = 129. + 63. * i as f32;
            text(ui, 246., y - 10., 16., LIGHT, title);
            text(ui, 246., y + 11., 13., MUTED, sub);
            if i < 3 {
                box_at(ui, r(246., y + 31., 504., 1.), 0, EDGE)
            }
        }
        for (i, n) in [30, 45, 60].into_iter().enumerate() {
            if button(
                ui,
                r(534. + 74. * i as f32, 111., 68., 36.),
                &n.to_string(),
                self.fps == n,
                false,
            ) {
                self.fps = n
            }
        }
        edit(ui, r(622., 174., 80., 36.), &mut self.seconds);
        text(ui, 715., 192., 15., MUTED, "сек");
        if button(
            ui,
            r(534., 237., 216., 36.),
            if self.binding {
                "Нажми клавиши…"
            } else {
                &self.key
            },
            self.binding,
            false,
        ) {
            self.binding = !self.binding;
            self.previous = std::array::from_fn(|k| super::pressed(k as i32));
        }
        for (i, t) in ["DXGI", "WGC"].into_iter().enumerate() {
            if button(
                ui,
                r(534. + 111. * i as f32, 300., 105., 36.),
                t,
                self.wgc == (i == 1),
                false,
            ) {
                self.wgc = i == 1
            }
        }
        box_at(ui, r(226., 365., 544., 100.), 14, CARD);
        text(ui, 246., 391., 16., LIGHT, "Папка для клипов");
        edit(ui, r(246., 410., 393., 37.), &mut self.dir);
        if button(ui, r(649., 410., 101., 37.), "Обзор…", false, false) {
            if let Ok(path) = unsafe { tray::browse() } {
                self.dir = path;
            }
        }
    }
    fn mixer(&mut self, ui: &mut Ui) {
        box_at(ui, r(226., 97., 544., 368.), 14, CARD);
        for (i, (label, hint)) in [
            ("Игра", "Активное окно"),
            ("Discord", "Голосовой чат"),
            ("Другие приложения", "Остальной звук Windows"),
            ("Микрофон", "Устройство по умолчанию"),
            ("Весь звук Windows", "Кроме микрофона"),
        ]
        .into_iter()
        .enumerate()
        {
            let y = 134. + 73. * i as f32;
            if i > 0 {
                box_at(ui, r(246., y - 37., 504., 1.), 0, EDGE)
            }
            text(ui, 246., y - 10., 16., LIGHT, label);
            text(ui, 246., y + 11., 13., MUTED, hint);
            let rect = r(452., y - 16., 204., 32.);
            let response = ui
                .interact(rect, ui.id().with(i), Sense::click_and_drag())
                .on_hover_cursor(CursorIcon::PointingHand);
            let value = &mut self.levels[i];
            if let Some(p) = response.interact_pointer_pos() {
                *value = ((p.x - rect.left()) / rect.width() * 150.)
                    .round()
                    .clamp(0., 150.) as u8;
            }
            if response.double_clicked() {
                *value = mixer::DEFAULT[i]
            }
            let w = rect.width() * (*value as f32) / 150.;
            let color = if *value > 100 {
                Color32::from_rgb(255, 190, 111)
            } else {
                MINT
            };
            box_at(ui, r(452., y - 3., 204., 6.), 3, EDGE);
            if w > 0. {
                box_at(ui, r(452., y - 3., w, 6.), 3, color);
            }
            ui.painter().circle_filled(
                pos2(452. + w, y),
                7.,
                if *value == 0 { MUTED } else { color },
            );
            ui.put(
                r(672., y - 17., 78., 34.),
                DragValue::new(value).range(0..=150).suffix(" %").speed(1.),
            );
        }
    }
    fn draw(&mut self, ui: &mut Ui) {
        box_at(ui, r(0., 0., 196., 564.), 0, Color32::from_rgb(21, 24, 33));
        box_at(ui, r(195., 0., 1., 564.), 0, EDGE);
        let p = ui.painter();
        p.circle_stroke(pos2(41., 43.), 15., Stroke::new(3., MINT));
        p.circle_filled(pos2(41., 43.), 7., MINT);
        text(ui, 64., 42., 22., LIGHT, "avidclipper");
        text(ui, 24., 100., 12., MUTED, "НАСТРОЙКИ");
        for (i, t) in ["Запись", "Аудио"].into_iter().enumerate() {
            let y = 144. + 51. * i as f32;
            let rect = r(14., y - 21., 168., 43.);
            let resp = ui
                .interact(rect, ui.id().with(t), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);
            if resp.clicked() {
                self.audio = i == 1;
                self.binding = false;
                self.err.clear();
            }
            let active = self.audio == (i == 1);
            let c = if active { MINT } else { MUTED };
            if active || resp.hovered() {
                box_at(ui, rect, 9, if active { ACTIVE } else { CARD })
            }
            if i == 0 {
                ui.painter().rect_stroke(
                    r(31., y - 7., 19., 14.),
                    3,
                    Stroke::new(1.6, c),
                    StrokeKind::Inside,
                );
                ui.painter().circle_filled(pos2(40.5, y), 3., c);
            } else {
                for (j, h) in [6., 13., 20., 10., 5.].into_iter().enumerate() {
                    box_at(ui, r(31. + j as f32 * 4., y - h / 2., 2., h), 1, c)
                }
            }
            text(ui, 63., y, 16., c, t);
        }
        text(ui, 24., 268., 12., MUTED, "БИТРЕЙТ ВИДЕО");
        for (i, rate) in tray::RATES.into_iter().enumerate() {
            let label = if rate == 0 {
                "Авто".to_owned()
            } else {
                rate.to_string()
            };
            if button(
                ui,
                r(
                    14. + (i % 3) as f32 * 58.,
                    289. + (i / 3) as f32 * 42.,
                    52.,
                    35.,
                ),
                &label,
                self.quality == rate,
                false,
            ) {
                self.quality = rate;
            }
        }
        let rate = tray::mbps(self.quality, self.fps);
        text(ui, 24., 389., 15., MINT, &format!("{rate} Мбит/с"));
        if let Ok(sec @ 2..=300) = self.seconds.trim().parse::<u32>() {
            text(
                ui,
                24.,
                413.,
                13.,
                MUTED,
                &format!("≈ {} МБ за {} с", (rate * sec + 4) / 8, sec),
            );
        }
        text(ui, 24., 448., 12., MUTED, "РАЗРЕШЕНИЕ");
        ui.scope_builder(UiBuilder::new().max_rect(r(20., 463., 156., 34.)), |ui| {
            ui.spacing_mut().interact_size.y = 32.;
            ComboBox::from_id_salt("resolution")
                .width(156.)
                .height(300.)
                .selected_text(
                    RichText::new(format!("{}p", self.height))
                        .color(MINT)
                        .size(16.),
                )
                .show_ui(ui, |ui| {
                    for h in avidclipper::Format::HEIGHTS {
                        let f = avidclipper::Format::new(h, 0);
                        ui.selectable_value(
                            &mut self.height,
                            h,
                            format!("{h}p   ·   {} × {h}", f.width),
                        );
                    }
                });
        });
        text(
            ui,
            24.,
            513.,
            15.,
            LIGHT,
            &format!("H.264  ·  {} FPS", self.fps),
        );

        text(ui, 24., 540., 12., MUTED, concat!("avidclipper  ", env!("CARGO_PKG_VERSION")));
        text(
            ui,
            226.,
            36.,
            27.,
            LIGHT,
            if self.audio {
                "Микшер звука"
            } else {
                "Запись клипов"
            },
        );
        let subtitle = if self.audio {
            "Громкость меняется только в клипах. 0% выключает источник.".to_string()
        } else if self.last.is_empty() {
            "Последние секунды игры по нажатию клавиш".into()
        } else {
            format!("Последний замер   {}", self.last)
        };
        let sub = ui.painter().with_clip_rect(r(226., 52., 544., 34.));
        sub.text(
            pos2(226., 70.),
            Align2::LEFT_CENTER,
            subtitle,
            FontId::proportional(14.),
            MUTED,
        );
        if self.audio {
            self.mixer(ui)
        } else {
            self.recording(ui)
        }
        if !self.err.is_empty() {
            ui.painter().with_clip_rect(r(226., 467., 544., 27.)).text(
                pos2(226., 481.),
                Align2::LEFT_CENTER,
                &self.err,
                FontId::proportional(14.),
                Color32::LIGHT_RED,
            );
        }
        if self.audio && button(ui, r(226., 499., 128., 41.), "Сбросить", false, false) {
            self.levels = mixer::DEFAULT
        }
        if button(ui, r(512., 499., 108., 41.), "Отмена", false, false) {
            ui.ctx().send_viewport_cmd(ViewportCommand::Close)
        }
        if button(ui, r(632., 499., 138., 41.), "Сохранить", false, true) {
            match self.save() {
                Ok(()) => {
                    APPLIED.store(true, Ordering::Release);
                    ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                }
                Err(e) => self.err = e,
            }
        }
    }
}
impl eframe::App for Panel {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        if self.binding {
            self.listen(ctx)
        }
        CentralPanel::default()
            .frame(Frame::NONE.fill(BG))
            .show(ctx, |ui| self.draw(ui));
    }
}
pub fn show() -> std::io::Result<()> {
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_inner_size([800., 564.])
            .with_resizable(false),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "avidclipper • Настройки",
        options,
        Box::new(|cc| {
            let mut fonts = FontDefinitions::default();
            if let Ok(data) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
                fonts
                    .font_data
                    .insert("Segoe".into(), FontData::from_owned(data).into());
                fonts
                    .families
                    .get_mut(&FontFamily::Proportional)
                    .unwrap()
                    .insert(0, "Segoe".into());
            }
            cc.egui_ctx.set_fonts(fonts);
            let mut v = Visuals::dark();
            cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
            v.widgets.inactive.weak_bg_fill = Color32::from_rgb(38, 42, 55);
            v.widgets.inactive.fg_stroke.color = LIGHT;
            v.selection.bg_fill = ACTIVE;
            v.selection.stroke.color = MINT;
            cc.egui_ctx.set_visuals(v);
            Ok(Box::new(Panel::new()))
        }),
    )
    .map_err(|e| std::io::Error::other(e.to_string()))?;
    if APPLIED.load(Ordering::Acquire) {
        std::process::exit(10)
    }
    Ok(())
}

#[test]
fn panel_input() {
    let ctx = Context::default();
    let mut panel = Panel::new();
    panel.fps = 60;
    let mut click = |x, y| {
        let pos = pos2(x, y);
        for press in [None, Some(true), Some(false)] {
            let mut input = RawInput {
                screen_rect: Some(r(0., 0., 800., 564.)),
                ..Default::default()
            };
            input.events.push(Event::PointerMoved(pos));
            if let Some(pressed) = press {
                input.events.push(Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                });
            }
            let _ = ctx.run(input, |ctx| {
                CentralPanel::default()
                    .frame(Frame::NONE)
                    .show(ctx, |ui| panel.draw(ui));
            });
        }
        (panel.audio, panel.fps, panel.levels[0])
    };
    assert_eq!(click(550., 129.).1, 30);
    assert!(click(80., 195.).0);
    assert_eq!(click(554., 134.).2, 75);
    assert_eq!(click(80., 144.), (false, 30, 75));
    click(151., 348.);
    click(90., 478.);
    click(90., 365.);
    assert_ne!(panel.height, 1080);
    assert_eq!(panel.quality, 60);
    assert_eq!(tray::mbps(tray::parse_rate(None), 45), 27);
    assert_eq!(tray::parse_rate(Some("999")), 0);
    panel.seconds = "301".into();
    assert!(panel.save().is_err());
}
