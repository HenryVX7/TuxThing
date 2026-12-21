use gtk::{glib::translate::ToGlibPtr, prelude::*};
use libloading::Library;
use std::{
    ffi::{c_char, c_int, CStr},
    sync::OnceLock,
};

const LIBRARY: &str = "libgtk-layer-shell.so.0";
const NAMESPACE: &CStr = c"tuxthing";
const LAYER_OVERLAY: c_int = 3;
const EDGE_RIGHT: c_int = 1;
const EDGE_TOP: c_int = 2;
const KEYBOARD_ON_DEMAND: c_int = 2;
const TRUE: c_int = 1;

type Surface = *mut gtk::ffi::GtkWindow;

struct LayerShell {
    is_supported: unsafe extern "C" fn() -> c_int,
    init_for_window: unsafe extern "C" fn(Surface),
    set_namespace: unsafe extern "C" fn(Surface, *const c_char),
    set_layer: unsafe extern "C" fn(Surface, c_int),
    set_anchor: unsafe extern "C" fn(Surface, c_int, c_int),
    set_margin: unsafe extern "C" fn(Surface, c_int, c_int),
    set_keyboard_mode: unsafe extern "C" fn(Surface, c_int),
    _library: Library,
}

fn load() -> Result<LayerShell, libloading::Error> {
    unsafe {
        let library = Library::new(LIBRARY)?;
        let is_supported = *library.get(c"gtk_layer_is_supported")?;
        let init_for_window = *library.get(c"gtk_layer_init_for_window")?;
        let set_namespace = *library.get(c"gtk_layer_set_namespace")?;
        let set_layer = *library.get(c"gtk_layer_set_layer")?;
        let set_anchor = *library.get(c"gtk_layer_set_anchor")?;
        let set_margin = *library.get(c"gtk_layer_set_margin")?;
        let set_keyboard_mode = *library.get(c"gtk_layer_set_keyboard_mode")?;
        Ok(LayerShell {
            is_supported,
            init_for_window,
            set_namespace,
            set_layer,
            set_anchor,
            set_margin,
            set_keyboard_mode,
            _library: library,
        })
    }
}

fn layer_shell() -> Option<&'static LayerShell> {
    static SHELL: OnceLock<Option<LayerShell>> = OnceLock::new();
    SHELL
        .get_or_init(|| {
            load()
                .inspect_err(|error| eprintln!("No layer shell, using a normal window: {error}"))
                .ok()
        })
        .as_ref()
}

pub fn attach(window: &gtk::ApplicationWindow, (width, height): (i32, i32), gap: i32) -> bool {
    let Some(shell) = layer_shell() else {
        return false;
    };
    if window.is_realized() || unsafe { (shell.is_supported)() } == 0 {
        return false;
    }
    window.set_size_request(width, height);
    let surface: Surface = window.upcast_ref::<gtk::Window>().to_glib_none().0;
    unsafe {
        (shell.init_for_window)(surface);
        (shell.set_namespace)(surface, NAMESPACE.as_ptr());
        (shell.set_layer)(surface, LAYER_OVERLAY);
        (shell.set_anchor)(surface, EDGE_TOP, TRUE);
        (shell.set_anchor)(surface, EDGE_RIGHT, TRUE);
        (shell.set_margin)(surface, EDGE_TOP, gap);
        (shell.set_margin)(surface, EDGE_RIGHT, gap);
        (shell.set_keyboard_mode)(surface, KEYBOARD_ON_DEMAND);
    }
    true
}
