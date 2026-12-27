//! Консоль в release-сборке под Windows.
//!
//! Release-бинарник собирается как GUI-приложение (`windows_subsystem = "windows"`),
//! поэтому при обычном запуске окно консоли не появляется. Для консольных команд
//! (`--login`, `--download`, `--probe`, ...) процесс подключается к консоли
//! родителя (PowerShell/cmd) и переоткрывает `CONOUT$`/`CONIN$`.

#[cfg(all(windows, not(debug_assertions)))]
mod imp {
    use std::ffi::c_void;
    use windows_sys::core::PCWSTR;
    use windows_sys::Win32::Foundation::{
        GetLastError, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE,
        STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };

    fn valid(h: HANDLE) -> bool {
        !h.is_null() && h != INVALID_HANDLE_VALUE
    }

    fn wide(name: &str) -> Vec<u16> {
        name.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Открыть устройство (`CONOUT$`, `CONIN$`, `NUL`) без прав наследования.
    fn open_device(name: &str, access: u32) -> HANDLE {
        let w = wide(name);
        // SAFETY: указатель на нуль-терминированную строку действителен на время вызова;
        // остальные аргументы — корректные константы Win32 API.
        unsafe {
            CreateFileW(
                w.as_ptr() as PCWSTR,
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        }
    }

    /// Есть ли у процесса пригодный стандартный вывод (консоль или перенаправление).
    pub fn stdout_is_valid() -> bool {
        // SAFETY: GetStdHandle не имеет предусловий и не владеет ресурсами.
        valid(unsafe { GetStdHandle(STD_OUTPUT_HANDLE) })
    }

    /// Вызывается только для консольных команд (`--login`, `--probe`, ...).
    pub fn setup_cli_console() {
        // Если stdout уже перенаправлен (pipeline/redirect) — не трогаем.
        if stdout_is_valid() {
            return;
        }
        // SAFETY: AttachConsole с ATTACH_PARENT_PROCESS либо подключает нас к консоли
        // родителя, либо возвращает 0 (консоли нет) — оба исхода безопасны.
        let attached = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } != 0;
        if attached {
            let out = open_device("CONOUT$", GENERIC_READ | GENERIC_WRITE);
            if valid(out) {
                // SAFETY: дескриптор принадлежит нашему процессу и остаётся открытым до выхода.
                unsafe {
                    SetStdHandle(STD_OUTPUT_HANDLE, out);
                }
            }
            let err = open_device("CONOUT$", GENERIC_READ | GENERIC_WRITE);
            if valid(err) {
                // SAFETY: см. выше.
                unsafe {
                    SetStdHandle(STD_ERROR_HANDLE, err);
                }
            }
            let inp = open_device("CONIN$", GENERIC_READ | GENERIC_WRITE);
            if valid(inp) {
                // SAFETY: см. выше.
                unsafe {
                    SetStdHandle(STD_INPUT_HANDLE, inp);
                }
            }
        }
        // Если консоли нет вовсе (запуск из Проводника), направляем вывод в NUL,
        // чтобы println! не паниковал.
        if !stdout_is_valid() {
            let nul = open_device("NUL", GENERIC_WRITE);
            if valid(nul) {
                // SAFETY: дескриптор NUL принадлежит процессу.
                unsafe {
                    SetStdHandle(STD_OUTPUT_HANDLE, nul);
                }
            }
            let nul_err = open_device("NUL", GENERIC_WRITE);
            if valid(nul_err) {
                // SAFETY: дескриптор NUL принадлежит процессу.
                unsafe {
                    SetStdHandle(STD_ERROR_HANDLE, nul_err);
                }
            }
        }
        let _ = GetLastError;
        let _ = std::ptr::null::<c_void>();
    }
}

#[cfg(not(all(windows, not(debug_assertions))))]
mod imp {
    pub fn stdout_is_valid() -> bool {
        true
    }

    pub fn setup_cli_console() {}
}

pub use imp::{setup_cli_console, stdout_is_valid};
