use anyhow::{Context, Result};
use std::{ffi::OsStr, os::windows::ffi::OsStrExt, path::Path};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR},
    System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW,
        RegOpenKeyExW, RegSetValueExW,
    },
};

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const VALUE_NAME: &str = "WeComAssistant";

pub fn configure(enabled: bool) -> Result<()> {
    let key_name = wide(OsStr::new(RUN_KEY));
    let value_name = wide(OsStr::new(VALUE_NAME));
    let mut key = std::ptr::null_mut();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            key_name.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut key,
        )
    };
    if !enabled && status == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    check(status).context("无法打开 Windows 当前用户的启动项")?;
    let key = Key(key);
    if enabled {
        let executable = std::env::current_exe().context("找不到企微助手的程序路径")?;
        let command = startup_command(&executable);
        let result = unsafe {
            RegSetValueExW(
                key.0,
                value_name.as_ptr(),
                0,
                REG_SZ,
                command.as_ptr().cast(),
                (command.len() * 2) as u32,
            )
        };
        check(result).context("无法写入开机自启设置")
    } else {
        let result = unsafe { RegDeleteValueW(key.0, value_name.as_ptr()) };
        if result == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        check(result).context("无法移除此程序的开机自启项")
    }
}

fn startup_command(executable: &Path) -> Vec<u16> {
    "\"".encode_utf16()
        .chain(executable.as_os_str().encode_wide())
        .chain("\" --autostart".encode_utf16())
        .chain([0])
        .collect()
}

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain([0]).collect()
}

fn check(status: WIN32_ERROR) -> std::io::Result<()> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(std::io::Error::from_raw_os_error(status as i32))
    }
}

struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn startup_command_quotes_the_actual_executable() {
        let command = startup_command(Path::new("D:\\My Files\\企微助手.exe"));
        assert_eq!(
            String::from_utf16(&command).unwrap(),
            "\"D:\\My Files\\企微助手.exe\" --autostart\0"
        );
    }
}
