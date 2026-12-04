//! Read process image identities for installer and tunnel handoff diagnostics.

use std::{
    ffi::OsString,
    io,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
};

use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW},
    },
};

use crate::Result;

pub(crate) struct ObservedProcess {
    pub pid: u32,
    pub name: String,
    pub image: Option<PathBuf>,
}

pub(crate) fn find_runtime_images() -> Result<Vec<ObservedProcess>> {
    observed_images(|name| {
        matches!(
            name,
            "lnwjud.exe" | "lnwjud-mcp-stdio.exe" | "tunnel-client.exe" | "cloudflared.exe"
        )
    })
}

pub(crate) fn observed_images(matches: impl Fn(&str) -> bool) -> Result<Vec<ObservedProcess>> {
    // The process snapshot and each queried process image handle are owned here.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error().into());
    }
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut available = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
    let mut observed = Vec::new();
    let mut path = vec![0_u16; 32_768];
    while available != 0 {
        let length = entry
            .szExeFile
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..length]).to_ascii_lowercase();
        if matches(&name) {
            match process_image(entry.th32ProcessID, &mut path) {
                Ok(image) => observed.push(ObservedProcess {
                    pid: entry.th32ProcessID,
                    name,
                    image: Some(image),
                }),
                Err(error) if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => (),
                Err(_) => observed.push(ObservedProcess {
                    pid: entry.th32ProcessID,
                    name,
                    image: None,
                }),
            }
        }
        available = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
    }
    let end = io::Error::last_os_error();
    if end.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
        return Err(end.into());
    }
    Ok(observed)
}

fn process_image(pid: u32, path: &mut [u16]) -> io::Result<PathBuf> {
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut length = path.len() as u32;
    // The query writes at most the supplied UTF-16 capacity and updates length.
    let ok = unsafe {
        QueryFullProcessImageNameW(process.as_raw_handle(), 0, path.as_mut_ptr(), &mut length)
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let reported = PathBuf::from(OsString::from_wide(&path[..length as usize]));
    Ok(dunce::canonicalize(&reported).unwrap_or(reported))
}

pub(crate) fn contained_image(image: &Path, root: &Path) -> bool {
    let mut actual = image.components();
    root.components().all(|expected| {
        actual.next().is_some_and(|component| {
            component
                .as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&expected.as_os_str().to_string_lossy())
        })
    }) && actual.next().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_image_lookup_uses_path_components() {
        let root = Path::new(r"C:\Program Files\lnwjud");
        assert!(contained_image(
            Path::new(r"c:\PROGRAM FILES\lnwjud\slots\A\lnwjud.exe"),
            root
        ));
        assert!(!contained_image(
            Path::new(r"C:\Program Files\lnwjud-copy\lnwjud.exe"),
            root
        ));
        assert!(!contained_image(
            Path::new(r"C:\another user\lnwjud.exe"),
            root
        ));
    }
}
