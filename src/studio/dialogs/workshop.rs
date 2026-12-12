use super::*;
const HOST: &str = "voxalike.com";

pub(super) struct Pack {
    slug: String,
    path: String,
}

impl Pack {
    pub(super) fn parse(input: &str) -> Result<Self> {
        let (_, resource) = https_resource(input.trim())?;
        let path = resource
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .trim_end_matches('/');
        let path = path
            .strip_prefix("/workshop/")
            .context("Enter a Voxalike Workshop pack address")?;
        let path = path.strip_suffix("/download").unwrap_or(path);
        let mut segments = path.split('/');
        let valid_segment = |value: &str| {
            value.len() <= 80
                && value
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                && value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        };
        let valid = segments.next().is_some_and(valid_segment)
            && segments.next().is_none_or(valid_segment)
            && segments.next().is_none();
        let slug = path.to_ascii_lowercase();
        ensure!(
            valid && slug != "download" && !slug.starts_with("creators/"),
            "Enter a Voxalike Workshop pack address"
        );
        Ok(Self {
            path: format!("/workshop/{slug}/download"),
            slug,
        })
    }

    pub(super) fn filename(&self) -> String {
        format!("voxalike-{}.zip", self.slug.replace('/', "--"))
    }
}

fn https_resource(input: &str) -> Result<(&'static str, &str)> {
    let (host, resource) = input
        .strip_prefix("https://")
        .and_then(|value| {
            let index = value.find('/')?;
            Some(value.split_at(index))
        })
        .context("Enter an HTTPS Voxalike Workshop pack address")?;
    let host = if host.eq_ignore_ascii_case(HOST) {
        HOST
    } else if host.eq_ignore_ascii_case("www.voxalike.com") {
        "www.voxalike.com"
    } else {
        anyhow::bail!("Only HTTPS links from voxalike.com/workshop are supported");
    };
    Ok((host, resource))
}

#[cfg(windows)]
fn redirect_resource(
    host: &'static str,
    resource: &str,
    location: &str,
) -> Result<(&'static str, String)> {
    let location = location.split('#').next().unwrap_or_default();
    ensure!(
        !location.is_empty()
            && !location
                .bytes()
                .any(|byte| byte.is_ascii_control() || byte == b'\\'),
        "Invalid Workshop redirect"
    );
    if location.starts_with("https://") {
        let (host, resource) = https_resource(location)?;
        return Ok((host, resource.to_owned()));
    }
    ensure!(
        !location.starts_with("//") && !location.contains("://"),
        "Unsupported Workshop redirect"
    );
    if location.starts_with('/') {
        return Ok((host, location.to_owned()));
    }
    let current = resource.split('?').next().unwrap_or("/");
    let parent = current.rsplit_once('/').map_or("", |(parent, _)| parent);
    Ok((host, format!("{parent}/{location}")))
}

#[cfg(windows)]
pub(super) fn download(pack: &Pack, output: &mut fs::File, cancel: &AtomicBool) -> Result<()> {
    use std::{ffi::c_void, ptr};
    use windows::{
        Win32::Networking::WinHttp::*,
        core::{PCWSTR, w},
    };

    struct Http(*mut c_void);
    impl Http {
        fn new(handle: *mut c_void) -> Result<Self> {
            if handle.is_null() {
                return Err(windows::core::Error::from_thread().into());
            }
            Ok(Self(handle))
        }
    }
    impl Drop for Http {
        fn drop(&mut self) {
            // Each synchronous WinHTTP handle is owned by this thread.
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }

    let mut host_name = HOST;
    let mut path = pack.path.clone();
    let null = PCWSTR::null();
    // WinHTTP handles TLS verification and the system proxy. Redirects are inspected before connecting.
    unsafe {
        let session = Http::new(WinHttpOpen(
            w!("Dubline/2"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null,
            null,
            0,
        ))?;
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, 30_000)?;
        let deadline = Instant::now() + Duration::from_secs(120);
        for redirect in 0..=3 {
            ensure!(!cancel.load(Ordering::Relaxed), "Download canceled");
            let host: Vec<u16> = host_name.encode_utf16().chain([0]).collect();
            let resource: Vec<u16> = path.encode_utf16().chain([0]).collect();
            let connection = Http::new(WinHttpConnect(session.0, PCWSTR(host.as_ptr()), 443, 0))?;
            let request = Http::new(WinHttpOpenRequest(
                connection.0,
                w!("GET"),
                PCWSTR(resource.as_ptr()),
                null,
                null,
                ptr::null(),
                WINHTTP_FLAG_SECURE,
            ))?;
            WinHttpSetOption(
                Some(request.0),
                WINHTTP_OPTION_REDIRECT_POLICY,
                Some(&WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes()),
            )?;
            WinHttpSendRequest(request.0, None, None, 0, 0, 0)?;
            WinHttpReceiveResponse(request.0, ptr::null_mut())?;
            let mut status = 0u32;
            let mut length = 4;
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null,
                Some(ptr::from_mut(&mut status).cast()),
                &mut length,
                ptr::null_mut(),
            )?;
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                ensure!(redirect < 3, "Too many Voxalike Workshop redirects");
                let mut location = [0u16; 4096];
                let mut length = (location.len() * 2) as u32;
                WinHttpQueryHeaders(
                    request.0,
                    WINHTTP_QUERY_LOCATION,
                    null,
                    Some(location.as_mut_ptr().cast()),
                    &mut length,
                    ptr::null_mut(),
                )?;
                let location =
                    String::from_utf16(&location[..(length as usize / 2).min(location.len())])?;
                (host_name, path) =
                    redirect_resource(host_name, &path, location.trim_end_matches('\0'))?;
                continue;
            }
            ensure!(status == 200, "Voxalike Workshop returned HTTP {status}");
            let mut total = 0u64;
            let mut bytes = [0u8; 64 * 1024];
            loop {
                ensure!(!cancel.load(Ordering::Relaxed), "Download canceled");
                ensure!(
                    Instant::now() < deadline,
                    "Voxalike Workshop download timed out"
                );
                let mut count = 0;
                WinHttpReadData(
                    request.0,
                    bytes.as_mut_ptr().cast(),
                    bytes.len() as u32,
                    &mut count,
                )?;
                if count == 0 {
                    break;
                }
                total += u64::from(count);
                ensure!(
                    total <= 3 * 1024 * 1024 * 1024,
                    "Voxalike pack is too large"
                );
                output.write_all(&bytes[..count as usize])?;
            }
            ensure!(total > 0, "The downloaded pack is empty");
            return Ok(());
        }
    }
    anyhow::bail!("Could not download the pack");
}

#[cfg(not(windows))]
pub(super) fn download(_: &Pack, _: &mut fs::File, _: &AtomicBool) -> Result<()> {
    anyhow::bail!("Workshop downloads require a Windows build")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workshop_normalizes_supported_links_and_limits_origin() {
        let pack =
            Pack::parse("https://www.voxalike.com/workshop/Audio/ReDub/download/?from=app#foo")
                .unwrap();
        assert_eq!(pack.filename(), "voxalike-audio--redub.zip");
        assert_eq!(pack.path, "/workshop/audio/redub/download");
        for address in [
            "http://voxalike.com/workshop/pack",
            "https://voxalike.com.example.com/workshop/pack",
            "https://voxalike.com:444/workshop/pack",
            "https://test@voxalike.com/workshop/pack",
            "https://voxalike.com/workshop/creators/demo",
            "https://voxalike.com/workshop/a/b/c",
            "https://voxalike.com/workshop/a%2Fb",
        ] {
            assert!(Pack::parse(address).is_err(), "{address}");
        }
    }

    #[test]
    fn workshop_accepts_categories_and_refuses_other_pages() {
        for (address, slug, filename) in [
            ("https://voxalike.com/workshop/My-Pack?ref=dubline", "my-pack", "voxalike-my-pack.zip"),
            ("https://www.voxalike.com/workshop/demo/download/", "demo", "voxalike-demo.zip"),
            ("  https://VOXALIKE.com/workshop/judge-mods/bankai  ", "judge-mods/bankai", "voxalike-judge-mods--bankai.zip"),
            ("https://voxalike.com/workshop/judge-mods/bankai/download", "judge-mods/bankai", "voxalike-judge-mods--bankai.zip"),
            ("https://voxalike.com/workshop/judge-mods/download", "judge-mods", "voxalike-judge-mods.zip"),
            ("https://voxalike.com/workshop/pack_1#reviews", "pack_1", "voxalike-pack_1.zip"),
        ] {
            let pack = Pack::parse(address).unwrap_or_else(|error| panic!("{address}: {error}"));
            assert_eq!((pack.slug.as_str(), pack.filename().as_str()), (slug, filename), "{address}");
            assert_eq!(pack.path, format!("/workshop/{slug}/download"));
        }
        for address in [
            "https://voxalike.com/workshop/download",
            "https://voxalike.com/workshop/",
            "https://voxalike.com/docs/dub-pack-format",
            "https://example.com/workshop/demo",
            "https://voxalike.com",
            "voxalike.com/workshop/demo",
            "https://voxalike.com/workshop/-demo",
            "https://voxalike.com/workshop/de..mo",
            &format!("https://voxalike.com/workshop/{}", "a".repeat(81)),
        ] {
            assert!(Pack::parse(address).is_err(), "{address}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn workshop_redirects_stay_on_voxalike() {
        let resource = "/workshop/demo/download?x=1";
        let follow = |location: &str| redirect_resource(HOST, resource, location);
        assert_eq!(follow("/files/demo.zip#part").unwrap(), (HOST, "/files/demo.zip".to_owned()));
        assert_eq!(follow("demo-pack.zip").unwrap(), (HOST, "/workshop/demo/demo-pack.zip".to_owned()));
        assert_eq!(follow("https://www.voxalike.com/cdn/demo.zip").unwrap(), ("www.voxalike.com", "/cdn/demo.zip".to_owned()));
        for location in ["https://evil.test/p.zip", "http://voxalike.com/p.zip", "//evil.test/p.zip", "ftp://voxalike.com/p.zip", "", "#only", "/p.zip\\..", "/p\r\nHost: evil", "https://user@voxalike.com/p.zip"] {
            assert!(follow(location).is_err(), "{location:?}");
        }
    }
}
