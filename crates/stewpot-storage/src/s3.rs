//! A bucket in an S3-compatible service, with the four calls that are needed.

use std::io;
use std::path::PathBuf;
use std::time::Duration;

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use stewpot_core::config::S3Toml;
use stewpot_core::store::Objects;
use tokio::time::Instant;

use crate::{cause, is_here, wait, Secret, PATIENCE};

/// See the module's description.
pub struct S3 {
    base: url::Url,
    bucket: String,
    region: String,
    prefix: String,
    keys: Secret,
    client: reqwest::Client,
}

/// What came back.
struct Answer {
    status: u16,
    body: Vec<u8>,
}

fn hex_sha256(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

fn mac(key: &[u8], data: &str) -> Vec<u8> {
    // A key of any length is fine for HMAC.
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).unwrap_or_else(|_| unreachable!());
    m.update(data.as_bytes());
    m.finalize().into_bytes().to_vec()
}

/// Percent-encoding as signatures want it.
fn encode(s: &str, slash: bool) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            b'/' if slash => "/".into(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A request to be signed.
struct Request<'a> {
    method: &'a str,
    host: &'a str,
    /// Encoded, as it is sent.
    path: &'a str,
    /// Encoded and sorted, as it is sent.
    query: &'a str,
    body_hash: &'a str,
    /// `20260102T030405Z`.
    time: &'a str,
    region: &'a str,
}

/// The `Authorization` header of AWS Signature Version 4.
fn sign(r: &Request, id: &str, secret: &str) -> String {
    let signed = "host;x-amz-content-sha256;x-amz-date";
    let canonical = format!(
        "{}\n{}\n{}\nhost:{}\nx-amz-content-sha256:{}\nx-amz-date:{}\n\n{signed}\n{}",
        r.method, r.path, r.query, r.host, r.body_hash, r.time, r.body_hash
    );
    let day = &r.time[..8];
    let scope = format!("{day}/{}/s3/aws4_request", r.region);
    let text = format!("AWS4-HMAC-SHA256\n{}\n{scope}\n{}", r.time, hex_sha256(canonical.as_bytes()));
    let key = [r.region, "s3", "aws4_request"].iter().fold(mac(format!("AWS4{secret}").as_bytes(), day), |k, part| mac(&k, part));
    format!("AWS4-HMAC-SHA256 Credential={id}/{scope},SignedHeaders={signed},Signature={}", hex::encode(mac(&key, &text)))
}

/// The text of every element `name`. The answers read this way hold no attributes on them, and
/// names of objects need no unescaping: only plain characters are ever used.
fn elements<'a>(xml: &'a str, name: &str) -> Vec<&'a str> {
    let (open, close) = (format!("<{name}>"), format!("</{name}>"));
    xml.split(&open).skip(1).filter_map(|rest| rest.split_once(&close)).map(|(text, _)| text).collect()
}

/// The error code in an answer, such as `NoSuchKey`. Nothing else of it is shown: it can repeat
/// parts of the request.
fn code(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let code = elements(&text, "Code").first().copied().unwrap_or_default().to_string();
    if code.len() <= 64 && code.bytes().all(|b| b.is_ascii_alphanumeric()) { code } else { String::new() }
}

impl S3 {
    /// The bucket named in the config. Nothing is sent yet.
    pub fn new(at: &S3Toml) -> Result<Self, String> {
        let base = url::Url::parse(&at.url).map_err(|_| "storage.s3.url is not a web address")?;
        let host = base.host_str().unwrap_or_default();
        if !base.username().is_empty() || base.password().is_some() || base.query().is_some() || base.fragment().is_some() || base.path() != "/" {
            return Err("storage.s3.url must be only https:// and a host; the bucket and the keys have their own settings".into());
        }
        match base.scheme() {
            "https" => {}
            "http" if is_here(host) => {}
            _ => return Err("storage.s3.url must start with https://, except for a service on this computer".into()),
        }
        let plain = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        let prefix = at.prefix.clone().unwrap_or_else(|| "stewpot".into());
        let region = at.region.clone().unwrap_or_else(|| "us-east-1".into());
        if !plain(&at.bucket) || !plain(&region) || !prefix.split('/').all(|p| plain(p) && !p.starts_with('.')) || at.bucket.starts_with('.') {
            return Err("storage.s3: the bucket, region and prefix can have letters, digits, '.', '_' and '-', and the prefix '/' too".into());
        }
        let mut b = stewpot_net::follow(reqwest::Client::builder())
            .https_only(base.scheme() == "https")
            // A redirect would take the data to a host the user did not name.
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(30))
            .user_agent("Stewpot");
        if let Some(p) = &at.ca_file {
            let pem = std::fs::read(p).map_err(|e| format!("{p}: {e}"))?;
            for c in reqwest::Certificate::from_pem_bundle(&pem).map_err(|_| format!("{p} is not a certificate in PEM form"))? {
                b = b.add_root_certificate(c);
            }
        }
        Ok(S3 {
            client: b.build().map_err(|e| cause(&e).to_string())?,
            bucket: at.bucket.clone(),
            region,
            prefix,
            keys: Secret::new(at.keys_file.as_deref(), &["STEWPOT_S3_ACCESS_KEY_ID", "STEWPOT_S3_SECRET_ACCESS_KEY"]),
            base,
        })
    }

    async fn once(&self, method: &str, name: &str, query: &str, body: &[u8]) -> Result<Answer, stewpot_net::Failed> {
        let keys = self.keys.known();
        let (id, secret) = (keys.first().map_or("", |k| k), keys.get(1).map_or("", |k| k));
        let host = match self.base.port() {
            Some(p) => format!("{}:{p}", self.base.host_str().unwrap_or_default()),
            None => self.base.host_str().unwrap_or_default().to_string(),
        };
        let path = if name.is_empty() { format!("/{}", self.bucket) } else { format!("/{}/{}", self.bucket, encode(name, true)) };
        let now = time::OffsetDateTime::now_utc();
        let time = format!("{:04}{:02}{:02}T{:02}{:02}{:02}Z", now.year(), u8::from(now.month()), now.day(), now.hour(), now.minute(), now.second());
        let body_hash = hex_sha256(body);
        let auth = sign(&Request { method, host: &host, path: &path, query, body_hash: &body_hash, time: &time, region: &self.region }, id, secret);
        let mut url = self.base.clone();
        url.set_path(&path);
        url.set_query(Some(query).filter(|q| !q.is_empty()));
        let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap_or_default();
        let sent = self
            .client
            .request(method.clone(), url)
            // Enough for a slow line: 50 kB a second.
            .timeout(Duration::from_secs(60 + body.len() as u64 / 50_000))
            .header("x-amz-content-sha256", body_hash)
            .header("x-amz-date", time)
            .header("authorization", auth);
        let sent = if method == reqwest::Method::PUT { sent.body(body.to_vec()) } else { sent };
        let r = stewpot_net::send_directly(sent).await?;
        Ok(Answer { status: r.status().as_u16(), body: r.bytes().await?.to_vec() })
    }

    /// Every call here can be repeated without harm: an object is only ever written with the same
    /// bytes. So a lost answer means asking again.
    fn call(&self, method: &str, name: &str, query: &str, body: &[u8]) -> io::Result<Answer> {
        // Says what is missing before anything is sent.
        self.keys.read()?;
        let place = self.place();
        wait(|| async move {
            let until = Instant::now() + PATIENCE;
            loop {
                let why = match self.once(method, name, query, body).await {
                    Ok(a) if a.status >= 500 || a.status == 429 => format!("status {} {}", a.status, code(&a.body)),
                    Ok(a) if (300..400).contains(&a.status) => {
                        return Err(io::Error::other(format!("{place} answered with a redirect, which is not followed. Is the region right?")));
                    }
                    Ok(a) => return Ok(a),
                    // Asking again changes nothing.
                    Err(stewpot_net::Failed::Refused(r)) => return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{place}: {r}"))),
                    Err(stewpot_net::Failed::Http(e)) => cause(&e.without_url()).to_string(),
                };
                if Instant::now() > until {
                    return Err(io::Error::new(io::ErrorKind::NotConnected, format!("{place} does not answer: {}", why.trim())));
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        })
    }

    fn refused(&self, a: &Answer) -> io::Error {
        let code = code(&a.body);
        let kind = if a.status == 401 || a.status == 403 { io::ErrorKind::PermissionDenied } else { io::ErrorKind::Other };
        io::Error::new(kind, format!("{} refused: status {} {code}", self.place(), a.status).trim_end().to_string())
    }

    fn full(&self, name: &str) -> String {
        format!("{}/{name}", self.prefix)
    }
}

impl Objects for S3 {
    fn place(&self) -> String {
        format!("bucket {} at {} (in {}/)", self.bucket, self.base.host_str().unwrap_or_default(), self.prefix)
    }

    fn private_files(&self) -> Vec<PathBuf> {
        self.keys.file.iter().cloned().collect()
    }

    fn secrets(&self) -> Vec<String> {
        // The ID of a key is no secret by itself, but nobody needs it either.
        self.keys.known()
    }

    fn put(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let a = self.call("PUT", &self.full(name), "", bytes)?;
        if a.status == 200 { Ok(()) } else { Err(self.refused(&a)) }
    }

    fn get(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        let a = self.call("GET", &self.full(name), "", b"")?;
        match a.status {
            200 => Ok(Some(a.body)),
            404 if code(&a.body) == "NoSuchKey" => Ok(None),
            _ => Err(self.refused(&a)),
        }
    }

    fn delete(&self, name: &str) -> io::Result<()> {
        let a = self.call("DELETE", &self.full(name), "", b"")?;
        match a.status {
            200 | 204 => Ok(()),
            404 if code(&a.body) == "NoSuchKey" => Ok(()),
            _ => Err(self.refused(&a)),
        }
    }

    fn list(&self, prefix: &str) -> io::Result<Vec<String>> {
        let mut out: Vec<String> = vec![];
        let own = self.full("");
        let mut after = String::new();
        loop {
            let start = if after.is_empty() { String::new() } else { format!("&start-after={}", encode(&after, false)) };
            let a = self.call("GET", "", &format!("list-type=2&prefix={}{start}", encode(&self.full(prefix), false)), b"")?;
            if a.status != 200 {
                return Err(self.refused(&a));
            }
            let text = String::from_utf8_lossy(&a.body);
            let more = elements(&text, "IsTruncated").first() == Some(&"true");
            let names = elements(&text, "Key");
            match names.last() {
                Some(l) if *l > after.as_str() => after = l.to_string(),
                None if !more => return Ok(out),
                _ => return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{} lists its objects in no order", self.place()))),
            }
            out.extend(names.iter().filter_map(|n| n.strip_prefix(&own)).map(String::from));
            if !more {
                return Ok(out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    /// The two examples in "Authenticating Requests: Using the Authorization Header" of the S3
    /// documentation that sign no further headers. Its keys are published there.
    #[test]
    fn signs_like_the_documentation() {
        let sig = |query: &str| {
            let r = Request {
                method: "GET",
                host: "examplebucket.s3.amazonaws.com",
                path: "/",
                query,
                body_hash: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
                time: "20130524T000000Z",
                region: "us-east-1",
            };
            sign(&r, &["AKIA", "IOSFODNN7EXAMPLE"].concat(), &["wJalrXUtnFEMI/K7MDENG", "/bPxRfiCYEXAMPLEKEY"].concat()).split("Signature=").nth(1).unwrap().to_string()
        };
        assert_eq!(sig("lifecycle="), "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543");
        assert_eq!(sig("max-keys=2&prefix=J"), "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7");
    }

    /// Answers each connection with the next of `answers`, and keeps what was asked. It is no S3:
    /// it shows what is done with answers a real one gives rarely.
    fn canned(answers: Vec<(&'static str, String)>) -> (String, Arc<Mutex<Vec<String>>>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (at, seen) = (format!("http://{}", l.local_addr().unwrap()), Arc::new(Mutex::new(vec![])));
        let log = seen.clone();
        std::thread::spawn(move || {
            for (status, body) in answers {
                let (mut c, _) = l.accept().unwrap();
                let mut buf = vec![];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let mut b = [0; 4096];
                    let n = c.read(&mut b).unwrap();
                    buf.extend_from_slice(&b[..n]);
                }
                log.lock().unwrap().push(String::from_utf8_lossy(&buf).into_owned());
                let _ = c.write_all(format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes());
            }
        });
        (at, seen)
    }

    fn at(url: &str, keys: &std::path::Path) -> S3Toml {
        S3Toml { url: url.into(), bucket: "b".into(), region: None, prefix: None, keys_file: Some(keys.display().to_string()), ca_file: None }
    }

    fn keys(t: &tempfile::TempDir) -> PathBuf {
        let p = t.path().join("keys");
        std::fs::write(&p, "made-up-id\nmade-up-secret\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        p
    }

    #[test]
    fn answers_are_read_with_care() {
        let t = tempfile::tempdir().unwrap();
        let error = |c: &str| format!("<Error><Code>{c}</Code><Message>made-up-secret</Message></Error>");
        let page = |keys: &[&str], more| format!("<R><IsTruncated>{more}</IsTruncated>{}</R>", keys.iter().map(|k| format!("<Contents><Key>{k}</Key></Contents>")).collect::<String>());
        let (url, seen) = canned(vec![
            ("503 Slow Down", error("SlowDown")),
            ("200 OK", String::new()),
            ("404 Not Found", error("NoSuchKey")),
            ("404 Not Found", error("NoSuchBucket")),
            ("403 Forbidden", error("SignatureDoesNotMatch")),
            ("307 Temporary Redirect\r\nlocation: http://127.0.0.1:1/", String::new()),
            ("200 OK", page(&["stewpot/x/1", "stewpot/x/2"], true)),
            ("200 OK", page(&["stewpot/x/3"], false)),
            ("200 OK", page(&["stewpot/x/1"], true)),
            ("200 OK", page(&["stewpot/x/1"], true)),
        ]);
        let s = S3::new(&at(&url, &keys(&t))).unwrap();
        s.put("x/1", b"abc").unwrap();
        assert_eq!(s.get("x/1").unwrap(), None);
        assert!(s.get("x/1").unwrap_err().to_string().contains("NoSuchBucket"), "a missing bucket is no missing object");
        let e = s.get("x/1").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        assert!(e.to_string().contains("SignatureDoesNotMatch") && !e.to_string().contains("made-up"), "{e}");
        assert!(s.get("x/1").unwrap_err().to_string().contains("redirect"));
        assert_eq!(s.list("x/").unwrap(), ["x/1", "x/2", "x/3"]);
        assert!(s.list("x/").unwrap_err().to_string().contains("no order"), "it does not go on forever");
        let seen = seen.lock().unwrap();
        assert!(seen[1].starts_with("PUT /b/stewpot/x/1 HTTP/1.1"), "it tried again: {}", seen[1]);
        assert!(seen[7].contains("&start-after=stewpot%2Fx%2F2 "), "{}", seen[7]);
        assert!(seen.iter().all(|r| !r.contains("made-up-secret")));
    }

    #[test]
    fn addresses_are_checked() {
        let t = tempfile::tempdir().unwrap();
        let k = keys(&t);
        for bad in ["http://s3.example.org", "ftp://localhost", "https://id:key@s3.example.org", "https://s3.example.org/bucket", "nothing"] {
            let e = S3::new(&at(bad, &k)).err().unwrap();
            assert!(!e.contains("key@"), "{e}");
        }
        for ok in ["https://s3.example.org", "http://localhost:9000", "http://[::1]:9000"] {
            S3::new(&at(ok, &k)).unwrap();
        }
        assert!(S3::new(&S3Toml { bucket: "a/b".into(), ..at("https://s3.example.org", &k) }).is_err());
        assert!(S3::new(&S3Toml { prefix: Some("../x".into()), ..at("https://s3.example.org", &k) }).is_err());
    }
}
