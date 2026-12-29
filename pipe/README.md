# The pipe

Joins the apps of a "Listen with friends" room and passes bytes on. What it passes on is
encrypted between the apps, so it knows no song and no name. It also shows the page of an invite, `/<code>`, whose button opens
the app.

It keeps nothing on disk. When it starts again, the host's app brings its room back with the same code.

Build it for a Linux server from any system (`rustup target add x86_64-unknown-linux-musl` once):

```bash
CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo build --release --locked --target x86_64-unknown-linux-musl
```

Put the program in `/usr/local/bin/nadavoria-pipe`, `nadavoria-pipe.service` in `/etc/systemd/system/`, then
`systemctl enable --now nadavoria-pipe`. It listens on `127.0.0.1:8770` only; nginx does the TLS in front of it:

```nginx
location / {
    proxy_pass http://127.0.0.1:8770;
    proxy_http_version 1.1;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "upgrade";
    proxy_set_header X-Real-IP $remote_addr;
    proxy_read_timeout 90s;
    access_log off;
}
```

`X-Real-IP` is what limits wrong codes per address: without it everybody shares one limit.
