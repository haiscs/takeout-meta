#![windows_subsystem = "windows"] // sin ventana negra de consola

mod engine;
mod lang;

use eframe::egui::{self, Color32, RichText, Vec2};
use engine::*;
use lang::{english, t, tf};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

const AZUL: Color32 = Color32::from_rgb(25, 103, 210);
const VERDE: Color32 = Color32::from_rgb(24, 128, 56);
const ROJO: Color32 = Color32::from_rgb(197, 34, 31);
const GRIS: Color32 = Color32::from_rgb(95, 99, 104);
const BORDE_AZUL: Color32 = Color32::from_rgb(10, 50, 120);
const BORDE_VERDE: Color32 = Color32::from_rgb(10, 70, 30);
const NARANJA: Color32 = Color32::from_rgb(200, 100, 0);

struct Task {
    p: Arc<Progress>,
    apply: bool,
    remove: Remove,
    folder: String,
    start: Instant,
    took: Option<Duration>,
    bytes0: (u64, u64), // bytes leídos/escritos al empezar
}

/// Velocidad de lectura/escritura de la app, suavizada.
#[derive(Default)]
struct Meter {
    last: Option<(Instant, u64, u64)>,
    read: f64,
    write: f64,
}

impl Meter {
    fn tick(&mut self) {
        let now = Instant::now();
        let (r, w) = (BYTES_READ.load(Relaxed), BYTES_WRITTEN.load(Relaxed));
        match self.last {
            Some((t, r0, w0)) => {
                let dt = now.duration_since(t).as_secs_f64();
                if dt >= 0.5 {
                    let k = 0.5; // suavizado
                    self.read = self.read * (1.0 - k) + k * (r - r0) as f64 / dt;
                    self.write = self.write * (1.0 - k) + k * (w - w0) as f64 / dt;
                    self.last = Some((now, r, w));
                }
            }
            None => self.last = Some((now, r, w)),
        }
    }
}

#[derive(Default)]
struct App {
    folder: String,
    task: Option<Task>,
    confirm: bool,
    reviewed: Option<String>, // carpeta revisada sin errores graves
    notice: Option<(String, Color32)>,
    meter: Meter,
    unit: Unit,
    delete_json: bool, // casilla "quitar los .json que ya no hacen falta"
    forever: bool,     // borrarlos para siempre en vez de enviarlos a la Papelera
}

impl App {
    fn running(&self) -> bool {
        self.task.as_ref().is_some_and(|t| t.took.is_none())
    }

    fn remove(&self) -> Remove {
        match (self.delete_json, self.forever) {
            (false, _) => Remove::Keep,
            (true, false) => Remove::RecycleBin,
            (true, true) => Remove::Forever,
        }
    }

    fn start(&mut self, apply: bool, ctx: &egui::Context) {
        let folder = self.folder.trim().trim_matches('"').to_string();
        let p = Arc::new(Progress::default());
        let (p2, ctx2, root) = (p.clone(), ctx.clone(), PathBuf::from(&folder));
        let remove = if apply { self.remove() } else { Remove::Keep };
        std::thread::spawn(move || {
            run(&root, apply, remove, 4, &p2);
            ctx2.request_repaint();
        });
        self.notice = None;
        self.meter = Meter::default();
        let bytes0 = (BYTES_READ.load(Relaxed), BYTES_WRITTEN.load(Relaxed));
        self.task = Some(Task { p, apply, remove, folder, start: Instant::now(), took: None, bytes0 });
    }
}

fn num(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(if english() { ',' } else { '.' });
        }
        out.push(ch);
    }
    out
}

fn dur(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{} h {} min", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{} min {} s", s / 60, s % 60)
    } else {
        format!("{s} s")
    }
}

/// Unidades del medidor. Bytes: KB/s, MB/s, GB/s. Bits: Kbps, Mbps, Gbps (1 byte = 8 bits).
#[derive(Clone, Copy, PartialEq, Default)]
enum Unit {
    KBs,
    #[default]
    MBs,
    GBs,
    Kbps,
    Mbps,
    Gbps,
}

impl Unit {
    const ALL: [Unit; 6] = [Unit::KBs, Unit::MBs, Unit::GBs, Unit::Kbps, Unit::Mbps, Unit::Gbps];
    fn name(self) -> &'static str {
        match self {
            Unit::KBs => "KB/s",
            Unit::MBs => "MB/s",
            Unit::GBs => "GB/s",
            Unit::Kbps => "Kbps",
            Unit::Mbps => "Mbps",
            Unit::Gbps => "Gbps",
        }
    }
    fn tip(self) -> &'static str {
        match self {
            Unit::KBs => t("Kilobytes por segundo (1 KB = 1.000 bytes)", "Kilobytes per second (1 KB = 1,000 bytes)"),
            Unit::MBs => t(
                "Megabytes por segundo (1 MB = 1.000.000 bytes). La que usa el Administrador de tareas.",
                "Megabytes per second (1 MB = 1,000,000 bytes). The one Task Manager uses.",
            ),
            Unit::GBs => t("Gigabytes por segundo (1 GB = 1.000 MB)", "Gigabytes per second (1 GB = 1,000 MB)"),
            Unit::Kbps => t("Kilobits por segundo (8 bits = 1 byte)", "Kilobits per second (8 bits = 1 byte)"),
            Unit::Mbps => t(
                "Megabits por segundo, como la velocidad de internet (8 Mbps = 1 MB/s)",
                "Megabits per second, like internet speeds (8 Mbps = 1 MB/s)",
            ),
            Unit::Gbps => t(
                "Gigabits por segundo, como la velocidad del USB (USB 3.0 = 5 Gbps)",
                "Gigabits per second, like USB speeds (USB 3.0 = 5 Gbps)",
            ),
        }
    }
    /// bytes por segundo -> valor en esta unidad
    fn conv(self, b: f64) -> f64 {
        match self {
            Unit::KBs => b / 1e3,
            Unit::MBs => b / 1e6,
            Unit::GBs => b / 1e9,
            Unit::Kbps => b * 8.0 / 1e3,
            Unit::Mbps => b * 8.0 / 1e6,
            Unit::Gbps => b * 8.0 / 1e9,
        }
    }
}

/// Coma decimal en español, punto en inglés.
fn dec(s: String) -> String {
    if english() { s } else { s.replace('.', ",") }
}

fn speed(bytes_per_s: f64, u: Unit) -> String {
    let v = u.conv(bytes_per_s);
    let n = if v >= 100.0 {
        num(v.round() as usize)
    } else if v >= 1.0 {
        dec(format!("{v:.1}"))
    } else {
        dec(format!("{v:.3}"))
    };
    format!("{n} {}", u.name())
}

fn speed_box(ui: &mut egui::Ui, label: &str, value: String, color: Color32) {
    egui::Frame::new()
        .fill(Color32::from_rgb(243, 245, 248))
        .stroke(egui::Stroke::new(1.0, color.gamma_multiply(0.6)))
        .corner_radius(6.0)
        .inner_margin(egui::Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.set_min_width(150.0);
            ui.vertical(|ui| {
                ui.label(RichText::new(label).size(13.0).color(GRIS));
                ui.label(RichText::new(value).size(19.0).strong().color(color));
            });
        });
}

fn big_button(ui: &mut egui::Ui, text: &str, color: Color32, outline: Color32, enabled: bool) -> bool {
    let b = egui::Button::new(RichText::new(text).size(17.0).strong().color(Color32::WHITE))
        .fill(if enabled { color } else { Color32::from_gray(190) })
        .stroke(egui::Stroke::new(2.5, if enabled { outline } else { Color32::from_gray(150) }))
        .corner_radius(6.0)
        .min_size(Vec2::new(250.0, 44.0));
    ui.add_enabled(enabled, b).clicked()
}

fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::group(ui.style()).fill(Color32::WHITE).inner_margin(14.0).corner_radius(8.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui)
    });
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if let Some(t) = &mut self.task
            && t.took.is_none()
            && t.p.finished.load(Relaxed)
        {
            t.took = Some(t.start.elapsed());
            if !t.apply && t.p.fatal.lock().unwrap().is_none() && !t.p.cancel.load(Relaxed) {
                self.reviewed = Some(t.folder.clone());
            }
            if t.apply {
                self.reviewed = None;
            }
        }
        if self.running() {
            self.meter.tick();
            ctx.request_repaint_after(Duration::from_millis(200));
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(ui.style()).fill(Color32::from_rgb(243, 245, 248)).inner_margin(20.0))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| self.body(ui, &ctx));
            });

        if self.confirm {
            self.confirm_dialog(&ctx);
        }
    }
}

impl App {
    fn body(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            ui.label(RichText::new(title()).size(26.0).strong().color(Color32::from_gray(30)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                for (on, name) in [(true, "English"), (false, "Español")] {
                    if ui.selectable_label(english() == on, name).clicked() {
                        lang::choose(on);
                        ctx.send_viewport_cmd(egui::ViewportCommand::Title(title().into()));
                    }
                }
            });
        });
        ui.add_space(2.0);
        ui.label(
            RichText::new(t(
                "Copia la fecha, el lugar (GPS), la descripción y las personas que Google guardó en los \
                 archivos .json a tus fotos y videos del Takeout. Solo escribe lo que falta o es distinto: \
                 los archivos que ya están al día no se tocan.",
                "Copies the date, place (GPS), description and people that Google saved in the .json files \
                 into your Takeout photos and videos. It only writes what is missing or different: files \
                 that are already up to date are left alone.",
            ))
            .size(15.0)
            .color(GRIS),
        );
        ui.add_space(14.0);

        let busy = self.running();

        // ---- Paso 1: carpeta
        card(ui, |ui| {
            ui.label(RichText::new(t("1.  Carpeta del Takeout", "1.  Takeout folder")).size(18.0).strong());
            ui.label(
                RichText::new(t(
                    "Por ejemplo: C:\\Users\\User\\Downloads\\Takeout",
                    "For example: C:\\Users\\User\\Downloads\\Takeout",
                ))
                .color(GRIS),
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let w = ui.available_width() - 130.0;
                if busy {
                    // Solo lectura, pero se puede seleccionar y copiar (Ctrl+C).
                    let mut ro: &str = &self.folder;
                    ui.add(egui::TextEdit::singleline(&mut ro).font(egui::TextStyle::Body).desired_width(w));
                } else {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.folder)
                            .font(egui::TextStyle::Body)
                            .desired_width(w)
                            .hint_text(t(
                                "Elige la carpeta con el botón o pega la ruta aquí",
                                "Pick the folder with the button or paste its path here",
                            )),
                    );
                }
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new(RichText::new(t("Elegir…", "Browse…")).size(16.0))
                            .min_size(Vec2::new(115.0, 30.0)),
                    )
                    .clicked()
                    && let Some(d) = rfd::FileDialog::new()
                        .set_title(t("Elige la carpeta del Takeout", "Pick the Takeout folder"))
                        .pick_folder()
                {
                    self.folder = d.display().to_string();
                }
            });
        });
        ui.add_space(12.0);

        // ---- Paso 2: acciones
        let folder_ok = std::path::Path::new(self.folder.trim().trim_matches('"')).is_dir();
        let reviewed_here = self.reviewed.as_deref() == Some(self.folder.trim().trim_matches('"'));
        card(ui, |ui| {
            ui.label(RichText::new(t("2.  Revisar y aplicar", "2.  Review and apply")).size(18.0).strong());
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if big_button(
                    ui,
                    t("Revisar (no cambia nada)", "Review (changes nothing)"),
                    AZUL,
                    BORDE_AZUL,
                    folder_ok && !busy,
                ) {
                    self.start(false, ctx);
                }
                ui.add_space(10.0);
                if big_button(
                    ui,
                    t("Aplicar cambios", "Apply changes"),
                    VERDE,
                    BORDE_VERDE,
                    folder_ok && !busy && reviewed_here,
                ) {
                    self.confirm = true;
                }
            });
            ui.add_space(6.0);
            ui.add_enabled(
                !busy,
                egui::Checkbox::new(
                    &mut self.delete_json,
                    RichText::new(t(
                        "Al aplicar, quitar los .json que ya no hacen falta",
                        "When applying, remove the .json files you no longer need",
                    ))
                    .size(15.0)
                    .color(Color32::from_gray(30)),
                ),
            )
            .on_hover_text(t(
                "Un .json solo se quita cuando todo lo que guarda (fecha, lugar, descripción y personas) \
                     ya quedó dentro de la foto o el video, sin errores.\n\
                     Se conservan los de formatos sin metadatos (BMP, TIFF…), los de HEIC con personas \
                     y los de videos con descripción o personas, \
                     porque esos datos no se pueden guardar dentro del archivo.",
                "A .json is only removed once everything in it (date, place, description and people) \
                     is inside the photo or video, with no errors.\n\
                     The ones for formats without metadata (BMP, TIFF…), HEIC photos with people and \
                     videos with a description or people are kept, because that data can't be stored \
                     inside the file.",
            ));
            ui.add_space(4.0);
            if self.delete_json {
                ui.add_enabled_ui(!busy, |ui| {
                    ui.horizontal(|ui| {
                        ui.add_space(24.0);
                        ui.radio_value(&mut self.forever, false, t("Enviar a la Papelera", "Send to the Recycle Bin"));
                        ui.radio_value(&mut self.forever, true, t("Borrar para siempre", "Delete permanently"));
                    });
                });
                ui.add_space(4.0);
            }
            let applied_here = self
                .task
                .as_ref()
                .is_some_and(|t| t.apply && t.took.is_some() && t.folder == self.folder.trim().trim_matches('"'));
            let hint = if !folder_ok && !self.folder.trim().is_empty() {
                (t("Esa carpeta no existe.", "That folder doesn't exist."), ROJO)
            } else if applied_here {
                (
                    t(
                        "Listo: los cambios ya están aplicados en esta carpeta.",
                        "Done: the changes are already applied in this folder.",
                    ),
                    VERDE,
                )
            } else if !reviewed_here {
                (
                    t(
                        "Primero pulsa «Revisar»: así ves qué se va a cambiar antes de tocar nada.",
                        "Press \"Review\" first: you'll see what would change before anything is touched.",
                    ),
                    GRIS,
                )
            } else {
                (
                    t(
                        "Revisión lista. Si los números te parecen bien, pulsa «Aplicar cambios».",
                        "Review done. If the numbers look right, press \"Apply changes\".",
                    ),
                    VERDE,
                )
            };
            ui.label(RichText::new(hint.0).color(hint.1));
        });
        ui.add_space(12.0);

        if let Some((msg, col)) = &self.notice {
            ui.label(RichText::new(msg).color(*col).size(15.0));
            ui.add_space(8.0);
        }

        // ---- Progreso y resultado
        let Some(task) = &self.task else { return };
        let p = task.p.clone();
        let (done, total) = (p.done.load(Relaxed), p.total.load(Relaxed));
        let elapsed = task.took.unwrap_or_else(|| task.start.elapsed());
        let fatal = p.fatal.lock().unwrap().clone();
        let cancelled = p.cancel.load(Relaxed);
        let mut save_report = false;
        let mut unit = self.unit;
        let (m_read, m_write) = (self.meter.read, self.meter.write);

        card(ui, |ui| {
            let title = match (task.took.is_some(), task.apply) {
                (false, false) => t("Revisando…", "Reviewing…"),
                (false, true) => t("Aplicando cambios…", "Applying changes…"),
                (true, false) => {
                    t("Resultado de la revisión (no se cambió nada)", "Review result (nothing was changed)")
                }
                (true, true) => t("Cambios aplicados", "Changes applied"),
            };
            ui.label(RichText::new(title).size(18.0).strong());
            ui.label(RichText::new(&task.folder).color(GRIS));
            ui.add_space(8.0);

            if let Some(e) = &fatal {
                ui.label(RichText::new(tf!("No se pudo terminar: {e}", "Couldn't finish: {e}")).color(ROJO).size(15.0));
                return;
            }

            let frac = if total > 0 { done as f32 / total as f32 } else { 0.0 };
            let mut text = if total == 0 {
                tf!(
                    "{}  ({} carpetas leídas)",
                    "{}  ({} folders read)",
                    p.phase.lock().unwrap(),
                    num(p.dirs.load(Relaxed))
                )
            } else {
                tf!("{} de {} archivos", "{} of {} files", num(done), num(total))
            };
            if task.took.is_none() && done > 50 && total > done {
                let rest = elapsed.mul_f64((total - done) as f64 / done as f64);
                text += &tf!("   ·   faltan unos {}", "   ·   about {} left", dur(rest));
            }
            ui.add(
                egui::ProgressBar::new(if task.took.is_some() && !cancelled { 1.0 } else { frac })
                    .text(text)
                    .desired_height(26.0),
            );
            ui.horizontal(|ui| {
                ui.label(RichText::new(tf!("Tiempo: {}", "Time: {}", dur(elapsed))).color(GRIS));
                if task.took.is_none() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(RichText::new(t("Detener", "Stop")).size(15.0)).clicked() {
                            p.cancel.store(true, Relaxed);
                        }
                    });
                } else if cancelled {
                    ui.label(RichText::new(t("Detenido antes de terminar.", "Stopped before finishing.")).color(ROJO));
                }
            });
            ui.add_space(6.0);
            let (r, w) = if task.took.is_none() {
                (m_read, m_write)
            } else {
                // al terminar: promedio de toda la tarea
                let s = elapsed.as_secs_f64().max(0.001);
                (
                    (BYTES_READ.load(Relaxed) - task.bytes0.0) as f64 / s,
                    (BYTES_WRITTEN.load(Relaxed) - task.bytes0.1) as f64 / s,
                )
            };
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(if task.took.is_some() {
                        t("Velocidad media en:", "Average speed in:")
                    } else {
                        t("Velocidad en:", "Speed in:")
                    })
                    .color(GRIS),
                );
                for u in Unit::ALL {
                    ui.selectable_value(&mut unit, u, RichText::new(u.name()).size(14.0)).on_hover_text(u.tip());
                }
            });
            let u = unit;
            ui.horizontal(|ui| {
                speed_box(ui, t("Lectura (bajada)", "Read"), speed(r, u), AZUL);
                speed_box(ui, t("Escritura (subida)", "Write"), speed(w, u), NARANJA);
                speed_box(ui, t("Ambas (total)", "Total"), speed(r + w, u), VERDE);
            });
            ui.add_space(10.0);

            let verb = if task.apply { "" } else { t(" (se haría)", " (would be done)") };
            let n_unmatched = p.unmatched.lock().unwrap().len();
            let json_del_label = match task.remove {
                Remove::RecycleBin => t(
                    ".json enviados a la Papelera (sus datos ya están dentro)",
                    ".json files sent to the Recycle Bin (their data is inside)",
                ),
                Remove::Forever => {
                    t(".json borrados (sus datos ya están dentro)", ".json files deleted (their data is inside)")
                }
                Remove::Keep => t(
                    ".json que ya no hacen falta (se podrían quitar)",
                    ".json files you no longer need (could be removed)",
                ),
            };
            let n_zone = p.get(C_ZONE);
            // (texto, cantidad, color, ¿añadir "se haría" en la revisión?)
            let rows: [(&str, usize, Color32, bool); 18] = [
                (
                    t("Ya estaban al día: no se escribe nada", "Already up to date: nothing is written"),
                    p.get(C_UPTODATE),
                    AZUL,
                    false,
                ),
                (
                    t("Fotos a las que se añade la fecha de captura", "Photos that get their capture date"),
                    p.get(C_DATE),
                    VERDE,
                    true,
                ),
                (
                    t("Fotos con la fecha corregida (era distinta)", "Photos with a corrected date (it was different)"),
                    p.get(C_DATE_FIX),
                    VERDE,
                    true,
                ),
                (
                    t("Fotos a las que se añade o corrige el lugar (GPS)", "Photos that get or fix their place (GPS)"),
                    p.get(C_GPS),
                    VERDE,
                    true,
                ),
                (
                    t("Videos a los que se añade o corrige el lugar (GPS)", "Videos that get or fix their place (GPS)"),
                    p.get(C_VGPS),
                    VERDE,
                    true,
                ),
                (
                    t("Fotos a las que se añade o corrige la descripción", "Photos that get or fix their description"),
                    p.get(C_DESC),
                    VERDE,
                    true,
                ),
                (
                    t("Fotos a las que se añaden las personas etiquetadas", "Photos that get their tagged people"),
                    p.get(C_PEOPLE),
                    VERDE,
                    true,
                ),
                (
                    t("Videos a los que se añade o corrige la fecha", "Videos that get or fix their date"),
                    p.get(C_VIDEO),
                    VERDE,
                    true,
                ),
                (
                    t(
                        "Otros formatos (BMP, TIFF…): solo la fecha del archivo",
                        "Other formats (BMP, TIFF…): file date only",
                    ),
                    p.get(C_OTHER),
                    GRIS,
                    true,
                ),
                (
                    t("Videos de «foto en movimiento»: fecha de su foto", "Motion photo clips: date from their photo"),
                    p.get(C_TWIN),
                    GRIS,
                    true,
                ),
                (
                    t(
                        "Sin .json: fecha tomada de la propia foto o video",
                        "No .json: date from the photo or video itself",
                    ),
                    p.get(C_OWN),
                    GRIS,
                    true,
                ),
                (
                    t("Sin .json: fecha sacada del nombre del archivo", "No .json: date from the file name"),
                    p.get(C_NAME),
                    GRIS,
                    true,
                ),
                (
                    t("Archivos con la fecha de Windows corregida", "Files with a corrected Windows date"),
                    p.get(C_FILETIME),
                    AZUL,
                    true,
                ),
                (
                    t(
                        "Hora distinta por zona horaria (se respeta la de la foto)",
                        "Different time zone (the photo's own time is kept)",
                    ),
                    n_zone,
                    if n_zone == 0 { GRIS } else { NARANJA },
                    false,
                ),
                (
                    t("Sin fecha en ningún sitio (no se tocan)", "No date anywhere (left untouched)"),
                    n_unmatched,
                    if n_unmatched == 0 { GRIS } else { ROJO },
                    false,
                ),
                (json_del_label, p.get(C_JSON_DEL), GRIS, false),
                (
                    t(
                        ".json que se conservan (tienen datos que no caben dentro)",
                        ".json files kept (they have data that doesn't fit inside)",
                    ),
                    p.get(C_JSON_KEEP),
                    GRIS,
                    false,
                ),
                (t("Errores", "Errors"), p.get(C_ERR), if p.get(C_ERR) == 0 { GRIS } else { ROJO }, false),
            ];
            egui::Grid::new("res").num_columns(2).striped(true).spacing([30.0, 8.0]).show(ui, |ui| {
                for (label, n, col, would) in rows {
                    let v = if would { verb } else { "" };
                    ui.label(RichText::new(format!("{label}{v}")).size(15.0));
                    ui.label(RichText::new(num(n)).size(17.0).strong().color(col));
                    ui.end_row();
                }
            });

            if task.took.is_some() {
                ui.add_space(10.0);
                let unmatched = p.unmatched.lock().unwrap();
                let errors = p.errors.lock().unwrap();
                let zone = p.zone.lock().unwrap();
                if !zone.is_empty() {
                    egui::CollapsingHeader::new(
                        RichText::new(tf!(
                            "Ver archivos con otra zona horaria ({})",
                            "Show files with a different time zone ({})",
                            num(zone.len())
                        ))
                        .size(15.0),
                    )
                    .id_salt("zona")
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(t(
                                "La hora del archivo y la de Google se diferencian en horas exactas: casi seguro \
                                 es la zona horaria. Se respeta la hora de la foto y la fecha de Windows se toma \
                                 de ella.",
                                "The file's time and Google's differ by whole hours: almost certainly the time zone. \
                                 The photo's own time is kept, and the Windows date is taken from it.",
                            ))
                            .color(GRIS),
                        );
                        list(ui, zone.iter().map(|(f, e)| format!("{}  —  {e}", short(f, &task.folder))));
                    });
                }
                if !unmatched.is_empty() {
                    egui::CollapsingHeader::new(
                        RichText::new(tf!(
                            "Ver archivos sin fecha en ningún sitio ({})",
                            "Show files with no date anywhere ({})",
                            num(unmatched.len())
                        ))
                        .size(15.0),
                    )
                    .id_salt("sin")
                    .show(ui, |ui| list(ui, unmatched.iter().map(|u| short(u, &task.folder))));
                }
                if !errors.is_empty() {
                    egui::CollapsingHeader::new(
                        RichText::new(tf!("Ver errores ({})", "Show errors ({})", num(errors.len()))).size(15.0),
                    )
                    .id_salt("err")
                    .show(ui, |ui| list(ui, errors.iter().map(|(f, e)| format!("{}  —  {e}", short(f, &task.folder)))));
                }
                if !unmatched.is_empty() || !errors.is_empty() || !zone.is_empty() {
                    ui.add_space(6.0);
                    save_report = ui
                        .button(
                            RichText::new(t("Guardar lista en Excel (.csv)…", "Save the list for Excel (.csv)…"))
                                .size(15.0),
                        )
                        .clicked();
                }
            }
        });

        self.unit = unit;
        if save_report
            && let Some(path) =
                rfd::FileDialog::new().set_file_name("informe-takeout.csv").add_filter("CSV", &["csv"]).save_file()
        {
            self.notice = Some(match write_report(&path, &p) {
                Ok(()) => (tf!("Lista guardada en {}", "List saved to {}", path.display()), VERDE),
                Err(e) => (tf!("No se pudo guardar: {e}", "Couldn't save: {e}"), ROJO),
            });
        }
    }

    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let (fecha, gps, video, borrables) = self
            .task
            .as_ref()
            .map(|t| (t.p.get(C_DATE) + t.p.get(C_DATE_FIX), t.p.get(C_GPS), t.p.get(C_VIDEO), t.p.get(C_JSON_DEL)))
            .unwrap_or_default();
        let r = egui::Modal::new(egui::Id::unique("confirmar")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.label(RichText::new(t("¿Aplicar los cambios?", "Apply the changes?")).size(20.0).strong());
            ui.add_space(8.0);
            ui.label(
                RichText::new(tf!(
                    "Se escribirá dentro de los archivos de:\n{}\n\n\
                     • {} fotos recibirán o corregirán su fecha de captura\n\
                     • {} fotos recibirán o corregirán su ubicación (GPS)\n\
                     • {} videos recibirán o corregirán su fecha\n\
                     • Todos tendrán la fecha correcta en Windows\n\n\
                     Los archivos que ya están al día no se escriben. Si la hora difiere en horas exactas \
                     (zona horaria), se respeta la de la foto. Aun así, conviene tener una copia de seguridad.",
                    "This will write inside the files in:\n{}\n\n\
                     • {} photos will get or fix their capture date\n\
                     • {} photos will get or fix their place (GPS)\n\
                     • {} videos will get or fix their date\n\
                     • All of them will have the right date in Windows\n\n\
                     Files that are already up to date aren't written. If the time differs by whole hours \
                     (time zone), the photo's own time is kept. Even so, it's best to have a backup.",
                    self.folder.trim(),
                    num(fecha),
                    num(gps),
                    num(video)
                ))
                .size(15.0),
            );
            let n = num(borrables);
            let warn = match self.remove() {
                Remove::Keep => None,
                Remove::RecycleBin => Some((
                    tf!(
                        "Además, unos {n} archivos .json que ya no hacen falta irán a la Papelera. Los demás se conservan.",
                        "Also, about {n} .json files you no longer need will go to the Recycle Bin. The rest are kept."
                    ),
                    NARANJA,
                )),
                Remove::Forever => Some((
                    tf!(
                        "Además se borrarán para siempre unos {n} archivos .json que ya no hacen falta. Los demás se conservan.",
                        "Also, about {n} .json files you no longer need will be permanently deleted. The rest are kept."
                    ),
                    ROJO,
                )),
            };
            if let Some((text, color)) = warn {
                ui.add_space(8.0);
                ui.label(RichText::new(text).size(15.0).strong().color(color));
            }
            ui.add_space(12.0);
            let mut ans = None;
            ui.horizontal(|ui| {
                if big_button(ui, t("Sí, aplicar", "Yes, apply"), VERDE, BORDE_VERDE, true) {
                    ans = Some(true);
                }
                if ui.add(egui::Button::new(RichText::new(t("Cancelar", "Cancel")).size(16.0)).min_size(Vec2::new(120.0, 44.0))).clicked() {
                    ans = Some(false);
                }
            });
            ans
        });
        match r.inner {
            Some(true) => {
                self.confirm = false;
                self.start(true, ctx);
            }
            Some(false) => self.confirm = false,
            None if r.should_close() => self.confirm = false,
            None => {}
        }
    }
}

fn short(p: &std::path::Path, root: &str) -> String {
    let s = p.display().to_string();
    s.strip_prefix(root).map(|r| r.trim_start_matches('\\').to_string()).unwrap_or(s)
}

fn list(ui: &mut egui::Ui, items: impl Iterator<Item = String>) {
    let items: Vec<String> = items.collect();
    egui::ScrollArea::vertical().id_salt(ui.next_auto_id()).max_height(180.0).show_rows(
        ui,
        18.0,
        items.len(),
        |ui, range| {
            for s in &items[range] {
                ui.label(RichText::new(s).monospace().size(13.0));
            }
        },
    );
}

fn title() -> &'static str {
    t("Arreglar fechas de Google Fotos", "Fix Google Photos dates")
}

fn main() -> eframe::Result {
    lang::detect();
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../icon/window.png")).unwrap_or_default();
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(title())
            .with_icon(icon)
            .with_inner_size([820.0, 760.0])
            .with_min_inner_size([640.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(
        "takeout-meta",
        opts,
        Box::new(|cc| {
            cc.egui_ctx.set_theme(egui::Theme::Light);
            cc.egui_ctx.all_styles_mut(|s| {
                for (style, font) in s.text_styles.iter_mut() {
                    font.size = match style {
                        egui::TextStyle::Heading => 24.0,
                        egui::TextStyle::Small => 12.0,
                        _ => 15.0,
                    };
                }
                s.spacing.item_spacing = Vec2::new(8.0, 6.0);
                s.spacing.button_padding = Vec2::new(10.0, 6.0);
            });
            // Al arrastrar una carpeta sobre el .exe, llega como primer argumento.
            let folder = std::env::args_os().nth(1).map(|a| a.to_string_lossy().into_owned()).unwrap_or_default();
            Ok(Box::new(App { folder, ..Default::default() }))
        }),
    )
}
