use anyhow::{Context, Result, ensure};
use oauth2::{
    AuthType, AuthUrl, AuthorizationCode, ClientId, CsrfToken, PkceCodeChallenge, RedirectUrl,
    Scope, TokenResponse, TokenUrl, basic::BasicClient,
};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::TcpListener,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

const CALLBACK_ADDRESS: &str = "127.0.0.1:5588";
const CALLBACK_URL: &str = "http://127.0.0.1:5588/login";

pub(super) fn access_token(
    client_id: &str,
    cancel: &CancellationToken,
    code_received: impl FnOnce(),
) -> Result<String> {
    let client = BasicClient::new(ClientId::new(client_id.to_owned()))
        .set_auth_type(AuthType::RequestBody)
        .set_auth_uri(AuthUrl::new(
            "https://accounts.spotify.com/authorize".to_owned(),
        )?)
        .set_token_uri(TokenUrl::new(
            "https://accounts.spotify.com/api/token".to_owned(),
        )?)
        .set_redirect_uri(RedirectUrl::new(CALLBACK_URL.to_owned())?);
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let (url, state) = client
        .authorize_url(CsrfToken::new_random)
        .add_scope(Scope::new("streaming".into()))
        .set_pkce_challenge(challenge)
        .url();
    let listener = TcpListener::bind(CALLBACK_ADDRESS)
        .context("Не удалось открыть локальный порт входа Spotify")?;
    listener.set_nonblocking(true)?;
    ensure!(!cancel.is_cancelled(), "Вход отменён");
    open::that_detached(url.as_str()).context("Не удалось открыть страницу входа Spotify")?;
    let code = wait_for_code(&listener, &state, cancel)?;
    drop(listener);
    ensure!(!cancel.is_cancelled(), "Вход отменён");
    code_received();
    let http = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let token = client
        .exchange_code(code)
        .set_pkce_verifier(verifier)
        .request(&http)
        .map_err(|error| match error {
            oauth2::RequestTokenError::Request(oauth2::HttpClientError::Reqwest(error))
                if error.is_timeout() =>
            {
                anyhow::anyhow!("Spotify не ответил вовремя на запрос обмена кода")
            }
            oauth2::RequestTokenError::Request(_) => {
                anyhow::anyhow!("Не удалось связаться со Spotify для обмена кода")
            }
            oauth2::RequestTokenError::ServerResponse(error)
                if matches!(
                    error.error(),
                    oauth2::basic::BasicErrorResponseType::InvalidGrant
                ) =>
            {
                anyhow::anyhow!("Код входа Spotify истёк или уже использован. Начните вход заново.")
            }
            oauth2::RequestTokenError::ServerResponse(_) => {
                anyhow::anyhow!("Spotify отклонил обмен кода входа")
            }
            _ => anyhow::anyhow!("Не удалось прочитать ответ Spotify при обмене кода"),
        })?;
    ensure!(!cancel.is_cancelled(), "Вход отменён");
    Ok(token.access_token().secret().to_owned())
}

fn wait_for_code(
    listener: &TcpListener,
    state: &CsrfToken,
    cancel: &CancellationToken,
) -> Result<AuthorizationCode> {
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        ensure!(!cancel.is_cancelled(), "Вход отменён");
        ensure!(
            Instant::now() < deadline,
            "Время ожидания входа Spotify истекло"
        );
        let (mut stream, _) = match listener.accept() {
            Ok(value) => value,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(1)))?;
        stream.set_write_timeout(Some(Duration::from_secs(1)))?;
        let mut request = String::new();
        let response = match BufReader::new(&mut stream)
            .take(8192)
            .read_line(&mut request)
        {
            Ok(_) => parse_redirect(&request, state.secret()),
            Err(_) => None,
        };
        let (status, text) = match response.as_ref() {
            Some(Ok(_)) => ("200 OK", "Код получен. Результат входа появится в ymtui."),
            Some(Err(_)) => ("200 OK", "Вход отклонён. Вернитесь в ymtui."),
            None => ("400 Bad Request", "Запрос входа не распознан."),
        };
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{text}",
            text.len()
        );
        if let Some(result) = response {
            return result;
        }
    }
}

fn parse_redirect(request: &str, expected_state: &str) -> Option<Result<AuthorizationCode>> {
    let mut parts = request.split_ascii_whitespace();
    if parts.next()? != "GET" {
        return None;
    }
    let path = parts.next()?;
    let url = reqwest::Url::parse(&format!("http://{CALLBACK_ADDRESS}{path}")).ok()?;
    if url.path() != "/login" || url.host_str() != Some("127.0.0.1") {
        return None;
    }
    let mut actual_state = None;
    let mut code = None;
    let mut denied = false;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "state" if actual_state.is_none() => actual_state = Some(value),
            "code" if code.is_none() => code = Some(value),
            "error" => denied = true,
            "state" | "code" => return None,
            _ => (),
        }
    }
    if actual_state.as_deref() != Some(expected_state) {
        return None;
    }
    Some(if denied {
        Err(anyhow::anyhow!("Вход Spotify отклонён"))
    } else {
        Ok(AuthorizationCode::new(code?.into_owned()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_callback_checks_path_and_state() {
        assert!(parse_redirect("GET /login?code=valid&state=wrong HTTP/1.1", "expected").is_none());
        assert!(
            parse_redirect("GET /other?code=valid&state=expected HTTP/1.1", "expected").is_none()
        );
        assert!(
            parse_redirect(
                "GET /login?error=access_denied&state=expected HTTP/1.1",
                "expected"
            )
            .unwrap()
            .is_err()
        );
        assert!(
            parse_redirect("GET /login?code=valid&state=expected HTTP/1.1", "expected")
                .unwrap()
                .is_ok()
        );
    }
}
