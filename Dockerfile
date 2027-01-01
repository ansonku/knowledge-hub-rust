FROM rust:1.101-slim-trixie AS build
WORKDIR /src
# 先只編譯套件：之後只改程式時，這一層可以重複使用。
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && cargo build --release --locked && rm -r src
COPY . .
RUN touch src/main.rs && cargo build --release --locked && cp target/release/km-rust /km-rust

FROM debian:trixie-slim
# poppler 抽出 PDF 文件的文字；poppler-data 是中日韓文字的對照表。
# pg_dump 和 psql 給備份使用，主要版本要和 postgres:17 相同。
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates postgresql-client-17 poppler-utils poppler-data && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 2101 media && useradd --system --uid 999 --gid media hub \
    && install -d -m 0700 -o hub /tmp/hub-mail /var/lib/knowledge-hub/documents /var/lib/knowledge-hub/state \
        /srv/deploy /srv/deploy/documents /srv/deploy/backups /srv/deploy/backups/site /srv/deploy/state
COPY --from=build /km-rust /usr/local/bin/km-rust
COPY deploy/python /usr/local/bin/python
# 映像檔是從哪個 commit 建立的，寫進每一份備份。
ARG REVISION=""
ENV HUB_REVISION=$REVISION LISTEN=0.0.0.0:8000
LABEL org.opencontainers.image.revision=$REVISION
USER hub
# 健康檢查寫在 compose.yaml：同一個映像檔也執行沒有網頁的 backup、messenger 和 faces。
CMD ["km-rust"]
