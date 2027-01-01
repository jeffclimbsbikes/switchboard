//! The main one's side of the connection to one machine. Every request has its own connection and its own
//! limits, so a slow or silent machine holds up nothing but the call that asked it.

use std::sync::Arc;
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use http::{HeaderValue, Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use super::keys::{Identity, KeyHash};
use super::tls::{self, Expect};
use super::wire::{
    ANSWER_LIMIT, Address, BODY_LIMIT, EVENT_LIMIT, ErrorBody, FOR_HEADER, NOT_PAIRED, PREFIX,
    WITHIN_HEADER, shorten, too_much,
};
use crate::api::{AccountError, Error, ErrorCode};

/// Why nothing useful came back from a machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trouble {
    /// No connection.
    Down(String),
    /// Connected, but no answer in time.
    Slow,
    /// The request went out and the connection broke before the answer was there.
    Lost,
    /// It showed another key than the one it was paired with.
    WrongKey,
    /// It does not know this switchboard (any more).
    NotPaired,
    /// It answered with something that makes no sense. The text is this side's, with at most a quote in it.
    Garbled(String),
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Down(why) => {
                // "Connection refused (os error 61)": the number helps nobody.
                f.write_str(why.split(" (os error").next().unwrap_or(why))
            }
            Self::Slow => f.write_str("no answer in time"),
            Self::Lost => f.write_str("the connection broke"),
            Self::WrongKey => f.write_str(
                "its key has changed; if it was set up again, remove it here and pair again",
            ),
            Self::NotPaired => f.write_str(
                "it no longer lets this switchboard control it; remove it here and pair again if that is not intended",
            ),
            Self::Garbled(what) => write!(f, "it sent something unexpected: {what}"),
        }
    }
}

#[derive(Debug)]
pub enum CallError {
    Trouble(Trouble),
    /// The machine understood and said no. The code is as it was sent.
    Refused {
        error: Error,
        code: String,
    },
    Account(AccountError),
}

impl From<Trouble> for CallError {
    fn from(t: Trouble) -> Self {
        Self::Trouble(t)
    }
}

#[derive(Debug, Clone)]
pub struct ClientTimes {
    pub connect: Duration,
    pub call: Duration,
    /// An event stream that says nothing for this long is gone.
    pub silence: Duration,
}

impl Default for ClientTimes {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(5),
            call: Duration::from_secs(10),
            silence: Duration::from_secs(40),
        }
    }
}

/// Ends the task that drives a connection together with whoever used it.
struct Driver(JoinHandle<()>);

impl Drop for Driver {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Clone)]
pub struct Client {
    pub address: Address,
    config: Arc<rustls::ClientConfig>,
    pub times: ClientTimes,
}

/// One request that is ready to go out.
pub struct Call<'a> {
    method: Method,
    path: &'a str,
    body: Option<Vec<u8>>,
    on_behalf_of: Option<&'a str>,
    time: Option<Duration>,
    limit: usize,
}

impl<'a> Call<'a> {
    pub fn get(path: &'a str) -> Self {
        Self {
            method: Method::GET,
            path,
            body: None,
            on_behalf_of: None,
            time: None,
            limit: ANSWER_LIMIT,
        }
    }

    pub fn delete(path: &'a str) -> Self {
        Self {
            method: Method::DELETE,
            ..Self::get(path)
        }
    }

    pub fn post(path: &'a str, body: &impl Serialize) -> Result<Self, CallError> {
        let refuse = |message: String| CallError::Refused {
            error: Error::new(ErrorCode::BadInput, message),
            code: "bad_input".into(),
        };
        let body = serde_json::to_vec(body).map_err(|e| refuse(e.to_string()))?;
        if body.len() > BODY_LIMIT {
            return Err(refuse(
                "That is too large to send to another machine: 12 MB with all attachments is the limit. Links are not counted.".into(),
            ));
        }
        Ok(Self {
            method: Method::POST,
            body: Some(body),
            ..Self::get(path)
        })
    }

    pub fn within(self, time: Duration) -> Self {
        Self {
            time: Some(time),
            ..self
        }
    }

    pub fn time(&self) -> Option<Duration> {
        self.time
    }

    /// Whether the other end does something when it gets this.
    pub fn changes(&self) -> bool {
        self.method != Method::GET
    }

    /// The largest answer worth reading, in bytes.
    pub fn up_to(self, limit: usize) -> Self {
        Self { limit, ..self }
    }

    pub fn on_behalf_of(self, who: Option<&'a str>) -> Self {
        Self {
            on_behalf_of: who,
            ..self
        }
    }
}

impl Client {
    pub fn new(
        address: Address,
        identity: &Identity,
        expect: Expect,
        times: ClientTimes,
    ) -> Result<Self, rustls::Error> {
        Ok(Self {
            address,
            config: tls::client(identity, expect)?,
            times,
        })
    }

    async fn connect(&self) -> Result<(KeyHash, TlsStream<TcpStream>), Trouble> {
        let down = |e: std::io::Error| match tls::is_wrong_key(&e) {
            true => Trouble::WrongKey,
            false => Trouble::Down(shorten(&e.to_string(), 200).into_owned()),
        };
        let connect = async {
            let tcp = TcpStream::connect((self.address.host.as_str(), self.address.port)).await?;
            tcp.set_nodelay(true)?;
            let name = ServerName::try_from("switchboard").map_err(std::io::Error::other)?;
            TlsConnector::from(self.config.clone())
                .connect(name, tcp)
                .await
        };
        let stream = timeout(self.times.connect, connect)
            .await
            .map_err(|_| Trouble::Down("no answer".into()))?
            .map_err(down)?;
        let key = tls::peer_key(stream.get_ref().1)
            .ok_or_else(|| Trouble::Garbled("no certificate".into()))?;
        Ok((key, stream))
    }

    /// The key of whoever is there.
    pub async fn key(&self) -> Result<KeyHash, Trouble> {
        self.connect().await.map(|(key, _)| key)
    }

    /// Connects, sends one request and gives back the answer's head.
    async fn open(
        &self,
        call: Call<'_>,
        last_event: Option<&str>,
    ) -> Result<(Response<Incoming>, Driver), Trouble> {
        let mut request = Request::builder()
            .method(call.method)
            .uri(format!("{PREFIX}{}", call.path))
            .header(header::HOST, "switchboard");
        if call.body.is_some() {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        let began = Instant::now();
        let time = call.time.unwrap_or(self.times.call);
        if let Some(who) = call.on_behalf_of {
            request = request.header(FOR_HEADER, super::wire::segment(who));
        }
        if let Some(id) = last_event {
            request = request.header("last-event-id", id);
        }
        let mut request = request
            .body(Full::new(Bytes::from(call.body.unwrap_or_default())))
            .map_err(|e| Trouble::Garbled(e.to_string()))?;

        let closed = |e: &hyper::Error| Trouble::Down(shorten(&e.to_string(), 200).into_owned());
        let mut again = true;
        loop {
            let (_, stream) = self.connect().await?;
            let (mut sender, connection) = http1::Builder::new()
                .max_headers(64)
                .max_buf_size(64 * 1024)
                .handshake(TokioIo::new(stream))
                .await
                .map_err(|e| closed(&e))?;
            // The other side counts from when it reads this; connecting has used some of it up.
            let left = time.saturating_sub(began.elapsed()).as_millis() as u64;
            request
                .headers_mut()
                .insert(WITHIN_HEADER, HeaderValue::from(left));
            let driver = Driver(tokio::spawn(async move {
                let _ = connection.await;
            }));
            match sender.try_send_request(request).await {
                Ok(response) => return Ok((response, driver)),
                Err(mut e) => match e.take_message() {
                    // Not a byte of it was sent: the machine made room for someone else, say.
                    Some(unsent) if again => request = unsent,
                    Some(_) => return Err(closed(e.error())),
                    None => return Err(Trouble::Lost),
                },
            }
            again = false;
        }
    }

    /// JSON in, JSON out.
    pub async fn call<T: DeserializeOwned>(&self, call: Call<'_>) -> Result<T, CallError> {
        let time = call.time.unwrap_or(self.times.call);
        let limit = call.limit;
        let exchange = async {
            let (response, _driver) = self.open(call, None).await?;
            let status = response.status();
            let body = Limited::new(response.into_body(), limit);
            let body = body.collect().await.map_err(|e| match e
                .is::<http_body_util::LengthLimitError>()
            {
                true => Trouble::Garbled("far too much".into()),
                false => Trouble::Lost,
            })?;
            Ok::<_, Trouble>((status, body.to_bytes()))
        };
        let (status, body) = timeout(time, exchange).await.map_err(|_| Trouble::Slow)??;
        if !status.is_success() {
            return Err(refusal(status, &body));
        }
        if too_much(&body) {
            return Err(Trouble::Garbled("far too much".into()).into());
        }
        // Not serde's own words: they repeat what the other side wrote.
        let value = serde_json::from_slice(&body).map_err(|e| {
            let place = format!("line {}, column {}", e.line(), e.column());
            Trouble::Garbled(format!("an answer that cannot be read at {place}"))
        })?;
        Ok(value)
    }

    /// Opens the event stream, going on after `last_id` when given.
    pub async fn events(&self, last_id: Option<&str>) -> Result<EventStream, CallError> {
        let open = self.open(Call::get("events"), last_id);
        let (response, driver) = timeout(self.times.call, open)
            .await
            .map_err(|_| Trouble::Slow)??;
        let status = response.status();
        if !status.is_success() {
            let body = Limited::new(response.into_body(), EVENT_LIMIT).collect();
            return Err(match timeout(self.times.call, body).await {
                Ok(Ok(body)) => refusal(status, &body.to_bytes()),
                _ => Trouble::Garbled(format!("HTTP {status}")).into(),
            });
        }
        Ok(EventStream {
            body: response.into_body(),
            buffer: BytesMut::new(),
            looked: 0,
            silence: self.times.silence,
            _driver: driver,
        })
    }
}

fn refusal(status: StatusCode, body: &[u8]) -> CallError {
    let mut body: ErrorBody = serde_json::from_slice(body).unwrap_or_default();
    if body.code == NOT_PAIRED {
        return Trouble::NotPaired.into();
    }
    if body.error.is_empty() {
        body.error = format!("The machine answered HTTP {}.", status.as_u16());
    }
    if body.account {
        return CallError::Account(body.into());
    }
    CallError::Refused {
        code: body.code.clone(),
        error: body.into(),
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ServerEvent {
    pub id: Option<String>,
    pub kind: String,
    pub data: String,
}

impl ServerEvent {
    fn parse(block: &str) -> Option<Self> {
        let mut event = Self::default();
        for line in block.lines() {
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "id" => event.id = Some(value.to_owned()),
                "event" => event.kind = value.to_owned(),
                "data" => event.data.push_str(value),
                _ => {}
            }
        }
        (!event.kind.is_empty()).then_some(event)
    }
}

pub struct EventStream {
    body: Incoming,
    buffer: BytesMut,
    /// Where in `buffer` to go on looking for the end of an event.
    looked: usize,
    silence: Duration,
    _driver: Driver,
}

impl EventStream {
    /// The next event, or why there will be none.
    pub async fn next(&mut self) -> Result<ServerEvent, Trouble> {
        loop {
            let from = self.looked.saturating_sub(1);
            if let Some(at) = self.buffer[from..].windows(2).position(|w| w == b"\n\n") {
                let block = self.buffer.split_to(from + at + 2);
                self.looked = 0;
                if let Some(event) = std::str::from_utf8(&block)
                    .ok()
                    .and_then(ServerEvent::parse)
                {
                    return Ok(event);
                }
                continue;
            }
            self.looked = self.buffer.len();
            if self.buffer.len() > EVENT_LIMIT {
                return Err(Trouble::Garbled("an event without an end".into()));
            }
            let frame = timeout(self.silence, self.body.frame())
                .await
                .map_err(|_| Trouble::Down("silent".into()))?;
            match frame {
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        self.buffer.extend_from_slice(&data);
                    }
                }
                _ => return Err(Trouble::Down("the connection ended".into())),
            }
        }
    }
}
