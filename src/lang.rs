//! Textos en español e inglés. El idioma inicial es el de Windows; si se elige otro, se recuerda.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

static ENGLISH: AtomicBool = AtomicBool::new(false);

pub fn english() -> bool {
    ENGLISH.load(Relaxed)
}

pub fn set_english(on: bool) {
    ENGLISH.store(on, Relaxed);
}

/// El texto en el idioma actual.
pub fn t(es: &'static str, en: &'static str) -> &'static str {
    if english() { en } else { es }
}

/// Como `format!`, con el texto en los dos idiomas.
macro_rules! tf {
    ($es:literal, $en:literal $(, $a:expr)* $(,)?) => {
        if $crate::lang::english() { format!($en $(, $a)*) } else { format!($es $(, $a)*) }
    };
}
pub(crate) use tf;

/// Único ajuste que guarda la app: el idioma elegido.
fn saved_file() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join("takeout-meta").join("language.txt"))
}

/// Cambia el idioma y lo recuerda para la próxima vez. Si no se puede guardar, no pasa nada.
pub fn choose(on: bool) {
    if on == english() {
        return;
    }
    set_english(on);
    if let Some(f) = saved_file() {
        let _ = f.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(f, if on { "en" } else { "es" });
    }
}

/// El idioma elegido la última vez; si no hay, español si Windows está en español, o inglés.
pub fn detect() {
    if let Some(s) = saved_file().and_then(|f| std::fs::read_to_string(f).ok()) {
        set_english(s.trim() != "es");
        return;
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetUserDefaultUILanguage() -> u16;
        }
        // Los 10 bits bajos son el idioma principal; 0x0A es español.
        // SAFETY: función de Windows sin parámetros ni requisitos previos.
        let id = unsafe { GetUserDefaultUILanguage() };
        set_english(id & 0x3ff != 0x0a);
    }
}
