//! Request admission, deadlines and CDN response policy.

use std::{
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

use ureq::http::{StatusCode, header};
use url::Url;

use crate::music::model::{EngineError, ErrorCode};

pub(super) const API_TIMEOUT: Duration = Duration::from_secs(12);
pub(super) const PLAY_START_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CDN_REDIRECTS: usize = 3;

#[derive(Clone, Copy, Default)]
pub(super) struct RequestLimits<'a> {
    pub deadline: Option<Instant>,
    pub cancelled: Option<&'a (dyn Fn() -> bool + Sync)>,
}

impl RequestLimits<'_> {
    pub fn remaining(self, default: Duration) -> Result<Duration, EngineError> {
        if self.cancelled.is_some_and(|cancelled| cancelled()) {
            return Err(EngineError::new(ErrorCode::Internal, "网易云请求已取消"));
        }
        match self.deadline {
            Some(deadline) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(timeout_error());
                }
                Ok(default.min(remaining))
            }
            None => Ok(default),
        }
    }
}

pub(super) fn timeout_error() -> EngineError {
    EngineError::new(ErrorCode::Timeout, "网易云请求超时，请稍后重试")
}

pub(super) struct RequestSlots {
    available: Mutex<usize>,
    returned: Condvar,
}

impl RequestSlots {
    pub fn new(slots: usize) -> Arc<Self> {
        Arc::new(Self {
            available: Mutex::new(slots),
            returned: Condvar::new(),
        })
    }

    pub fn acquire(
        self: &Arc<Self>,
        limits: RequestLimits<'_>,
    ) -> Result<RequestSlot, EngineError> {
        let mut available = self.available.lock().unwrap();
        loop {
            let wait = limits.remaining(Duration::from_millis(50))?;
            if *available > 0 {
                *available -= 1;
                return Ok(RequestSlot(Arc::clone(self)));
            }
            available = self.returned.wait_timeout(available, wait).unwrap().0;
        }
    }
}

pub(super) struct RequestSlot(Arc<RequestSlots>);

impl Drop for RequestSlot {
    fn drop(&mut self) {
        *self.0.available.lock().unwrap() += 1;
        self.0.returned.notify_one();
    }
}

pub(super) fn http_error(status: StatusCode, headers: &ureq::http::HeaderMap) -> EngineError {
    let message = match status.as_u16() {
        408 | 504 => return timeout_error(),
        429 => match headers
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
        {
            Some(seconds) => format!("网易云请求过于频繁，请在 {seconds} 秒后重试"),
            None => "网易云请求过于频繁，请稍后重试".to_string(),
        },
        500..=599 => format!("网易云服务暂时不可用（HTTP {status}）"),
        _ => format!("网易云请求失败（HTTP {status}）"),
    };
    EngineError::new(ErrorCode::Internal, message)
}

#[derive(Debug)]
pub(super) enum AudioHttpError {
    Expired(EngineError),
    Failed(EngineError),
}

impl AudioHttpError {
    pub fn into_engine_error(self) -> EngineError {
        match self {
            Self::Expired(error) | Self::Failed(error) => error,
        }
    }
}

impl From<EngineError> for AudioHttpError {
    fn from(value: EngineError) -> Self {
        Self::Failed(value)
    }
}

pub(super) fn allowed_audio_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url
            .host_str()
            .is_some_and(|host| host == "music.126.net" || host.ends_with(".music.126.net"))
}

pub(super) fn open_audio_response(
    agent: &ureq::Agent,
    url: &str,
    user_agent: &str,
    referer: &str,
    limits: RequestLimits<'_>,
) -> Result<ureq::http::Response<ureq::Body>, AudioHttpError> {
    let invalid_url = || EngineError::new(ErrorCode::Shape, "网易云返回了无效的音频地址");
    let mut url = Url::parse(url).map_err(|_| invalid_url())?;
    for hop in 0..=MAX_CDN_REDIRECTS {
        if !allowed_audio_url(&url) {
            return Err(invalid_url().into());
        }
        let remaining = limits.remaining(PLAY_START_TIMEOUT)?;
        let response = agent
            .get(url.as_str())
            .header(header::USER_AGENT, user_agent)
            .header(header::REFERER, referer)
            .header(header::ACCEPT_ENCODING, "identity")
            .config()
            .max_redirects(0)
            .https_only(true)
            .timeout_resolve(Some(remaining))
            .timeout_connect(Some(remaining.min(CONNECT_TIMEOUT)))
            .timeout_recv_response(Some(remaining))
            .build()
            .call()
            .map_err(transport_error)?;
        limits.remaining(PLAY_START_TIMEOUT)?;

        let status = response.status();
        match status.as_u16() {
            200 => return Ok(response),
            301 | 302 | 303 | 307 | 308 if hop < MAX_CDN_REDIRECTS => {
                let location = response
                    .headers()
                    .get(header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .ok_or_else(invalid_url)?;
                url = url.join(location).map_err(|_| invalid_url())?;
            }
            401 | 403 | 404 | 410 => {
                return Err(AudioHttpError::Expired(http_error(
                    status,
                    response.headers(),
                )));
            }
            206 => {
                return Err(
                    EngineError::new(ErrorCode::Shape, "网易云音频响应只包含部分内容").into(),
                );
            }
            _ => return Err(http_error(status, response.headers()).into()),
        }
    }
    unreachable!("the final redirect is rejected")
}

pub(super) fn transport_error(err: ureq::Error) -> EngineError {
    match err {
        ureq::Error::Timeout(_) => timeout_error(),
        ureq::Error::BodyExceedsLimit(_) => {
            EngineError::new(ErrorCode::Shape, "网易云响应超过大小限制")
        }
        other => EngineError::new(
            ErrorCode::Internal,
            format!("无法读取网易云音乐，请检查网络及系统代理后重试: {other}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn cdn_redirects_validate_each_target_before_sending() {
        for (target, allowed) in [
            ("/full.mp3", true),
            ("https://m702.music.126.net/full.mp3", true),
            ("http://m702.music.126.net/full.mp3", false),
            ("https://example.invalid/full.mp3", false),
        ] {
            let calls = Arc::new(AtomicUsize::new(0));
            let recorded = Arc::clone(&calls);
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .middleware(
                    move |request: ureq::http::Request<ureq::SendBody>,
                          _: ureq::middleware::MiddlewareNext<'_>| {
                        let call = recorded.fetch_add(1, Ordering::Relaxed);
                        assert_eq!(request.headers()[header::ACCEPT_ENCODING], "identity");
                        let mut response = ureq::http::Response::builder();
                        if call == 0 {
                            response = response.status(302).header(header::LOCATION, target);
                        }
                        Ok(response
                            .body(ureq::Body::builder().data("fixture"))
                            .unwrap())
                    },
                )
                .build()
                .into();
            let result = open_audio_response(
                &agent,
                "https://m701.music.126.net/start.mp3",
                "fixture",
                "https://music.163.com/",
                RequestLimits::default(),
            );
            assert_eq!(result.is_ok(), allowed);
            assert_eq!(calls.load(Ordering::Relaxed), if allowed { 2 } else { 1 });
        }
    }

    #[test]
    fn only_expired_cdn_addresses_may_request_a_new_url() {
        for (status, expired) in [
            (403, true),
            (410, true),
            (429, false),
            (503, false),
            (206, false),
        ] {
            let agent = ureq::Agent::config_builder()
                .middleware(
                    move |_: ureq::http::Request<ureq::SendBody>,
                          _: ureq::middleware::MiddlewareNext<'_>| {
                        Ok(ureq::http::Response::builder()
                            .status(status)
                            .body(ureq::Body::builder().data(""))
                            .unwrap())
                    },
                )
                .build()
                .into();
            let error = open_audio_response(
                &agent,
                "https://m701.music.126.net/test.mp3",
                "fixture",
                "https://music.163.com/",
                RequestLimits::default(),
            )
            .unwrap_err();
            assert_eq!(matches!(error, AudioHttpError::Expired(_)), expired);
        }
    }
}
