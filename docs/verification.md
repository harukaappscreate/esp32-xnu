# 検証記録（0.7.0: 対話シェル＋純整数フォルマント音声合成）

カーネル、PC 版、QEMU、ESP32-S3 実機の記録は 0.7.0 の物です。
過去の記録はそのまま保存してあります。

- 0.5.0（自作 PID 1 `hello from haruka_apps`、3 回連続合格）: [`verification_0.5.0.md`](verification_0.5.0.md) / [`captures/v0.5.0/`](../captures/v0.5.0/)
- 0.4.0（BSD 著作権行まで、3 回連続合格）: [`verification_0.4.0.md`](verification_0.4.0.md) / [`captures/v0.4.0/`](../captures/v0.4.0/)

## 確かめたこと

### 1. 対象カーネルと自作 PID 1（対話シェル＋音声合成）
- 対象: `xnu-12377.121.6`（`RELEASE_ARM64_VMAPPLE`, `arm64e`, `RC_DARWIN_KERNEL_VERSION=25.5.0`）、パッチ `0001`〜`0027`（27 本。0.6.0 / 0.7.0 での追加パッチは 0 本）
- 依存タグ: `AvailabilityVersions-155`、`libdispatch-1542.0.4`、`libpthread-539.100.4`（`libpthread_kern.a` 静的リンク）、`xnu-8796.141.3`（`EXTERNAL_HEADERS/TrustCache` のみ）
- 起動引数: `debug=0xc serial=3 cpus=1 keepsyms=1 -noprogress rd=md0 allow_static_exec`（シリアル入力のため `serial=1` → `serial=3`）
- 自作 PID 1（`init/start.S`, `init/shell.c`, `init/synth.h`, `init/synth.c`, MIT, `17,552 B`）: `libSystem`・`dyld`・浮動小数点・外部ライブラリを使わない静的 `arm64` Mach-O（`-Wl,-adhoc_codesign`, `-fno-vectorize -fno-slp-vectorize`）。
  - コマンド: `hello`, `help`, `uname`, `mem`, `say <romaji>`（不明な入力は `unknown: <入力>`）
  - 音声合成: 8 kHz 16-bit LE モノラルの純整数フォルマント合成（`pcm_buf` 48 KiB = 3 ページ）。計算中に OSC `\x1b]S,...\x07` で波形進捗、完了時に `\x1b]A,...\x07` で番地・長さ・FNV-32 を通知する。
- `tools/pack_xnu_qemu.py`: `LC_DYLD_CHAINED_FIXUPS` 64,815 件（`auth=34,822`, `unauth=29,993`）を解決し、PAC 命令 **80,717 個**（`nop` 52,056 / `br` 901 / `blr` 12,066 / `ret` 15,694 / `eret` 0）を 1:1 で非 PAC 命令に置換（`pacga` 17 個は保持）。RAM ディスク `32,768 B`、`kernel_mem.bin` = `14,843,904 B`。
- 出力した主な行:
  ```text
  Darwin Kernel Version 25.5.0: Fri Dec 25 04:45:40 UTC 2026; haruka_apps:xnu-12377.121.6/RELEASE_ARM64_VMAPPLE
  vm_page_bootstrap: 2072 free pages, 936 wired pages
  Copyright (c) 1982, 1986, 1989, 1991, 1993
  hello from haruka_apps
  ```
  バナーの日時は、0.7.0 のカーネルをリンクした日時ではなく、前版の `BUILD/` を継続して使ったため `Fri Dec 25 04:45:40 UTC 2026` のままです。

### 2. 0.5.0 で残していた `exec.rs` の 2 件の修正（0.7.0 に含まれる）
- `crates/aarch64-core/src/exec.rs`:
  - `enter_el1_exception`（124–125 行付近）: `PSTATE.ALLINT` の設定元を `SCTLR_EL1` ビット 61（`NMI`）からビット 62（`SPINTMASK`）へ修正済み。
  - `take_el0_undef`（161, 743, 819, 849, 912, 934 行付近）: EL0 からの `ERET`/`ERETAA`/`ERETAB`、特権 `MSR (imm)`、`SYS`、許可外の `MRS`/`MSR` を未定義命令例外（`VBAR_EL1+0x400`, `EC=0x00, IL=1`）でトラップするよう修正済み。
- 単体テスト（`publish/esp32-xnu/` 内で `cargo test --release`）: `v060_spintmask_and_el0_sysreg_traps` を含む `aarch64-core` **9/9**、`vmapple-machine` **15/15** 合格（0.7.0 の実機 `.bin` もこれら修正の後にビルド）。

### 3. QEMU 11.2.0 との 1 命令ロックステップと PC 版単体実行
- **QEMU 11.2.0 との比較**（`-icount shift=0,sleep=on`）:
  - **`136,020,689 / 136,020,689` 命令一致**（`mask_pac=false`, `pac_masked_diffs=0`, `pacga_synced=1,825`, `fiqs=100`, `uart_fr_synced=38`, `PSTATE_MASK=0xF1C0_33CF`）
  - 自動入力の `hello`/`help`/`uname`/`mem` と、`hello` の音声（`21,120` サンプル、`fnv32=0x5a83f922`）が一致。
  - `uart_fr_synced=38` は、文字が届く時点が違うため、`UARTFR` の受信の有無（`RXFE`）を QEMU の値に合わせた回数。`UARTDR` で読んだ入力文字も QEMU の値に合わせた。
  - 未比較: `PSTATE` の `TCO`/`BTYPE`、`V0..V31`、システムレジスタ、`pacga` 上位 32 ビット（QEMU 値で同期）。
- **PC 版単体実行（`VirtualTimer` 1:1）**:
  - `FlatRam` と `CompressedSparseRam`（`hot_frames=384`, 8 MiB プール = 512 ページ）の両方で `131,580,007` 命令、26/26 チェックポイント、最終値（`PC=0xFFFFFE0007A708D4`, `CHK=0x8A36AE4A85414201`, `prompts=5`, `rx=21`）、`hello` 音声 `fnv32=0x5a83f922` が完全一致。

### 4. ESP32-S3 実機検証（0.7.0、1 回、SD カードなし）
- 記録: [`captures/talk_20261225_112753Z/`](../captures/talk_20261225_112753Z/)（`session.log`, `lcd_01.png`, 音声 WAV 2 本。`session.log` は `--- ESP32XNU_LOG_BEGIN ---`〜`--- ESP32XNU_LOG_END ---` の区間のみ）
- 実機で実行した `.bin`（`esp32xnu_070_all.bin`, `15,958,016 B`）は、同じソースをパッケージ名だけ違う親フォルダ（`esp32mac-sdbench` / `esp32mac-xnu`）でビルドした物であり、公開準備にあたって焼き直し・再ビルドは行っていません。
- Phase 1（自動検証）の結果:
  - `rst=Some(CoreUsbUart)`
  - `INSNS=131580007 (PC match) CHK=26/26 OK`
  - `FINAL pc=0xFFFFFE0007A708D4 chk=0x8A36AE4A85414201 prompts=5 rx=21`
  - `EMU=747467ms (176034 insns/s)` / `WALL=750140ms (175407 insns/s)`
  - `MEM pk=415/512p h=384 c=31p (489KB)`
  - `SW evict=545 (z=200 fl=3 cmp=342 raw=0) reload=102 (z=6 fl=0 dec=96 raw=0) compact=0 verify_ok=96 cow=130 z=697`
  - `IO r=3702 w=3656 tx=3646B cmp=0`
  - `AUDIO #1 OK n=21120 fnv=0x5A83F922`（`audio_01_hello.wav`, 2.64 秒）
  - `lcd_01.png`（8,374 B, 640×480 2 倍拡大, `fnv32=0x6dade9f7 OK`）。画面の `RO=0` は、数えた値ではなく固定の文字
- 同梱している音声 WAV（同じセッションから抜粋）:

| WAV ファイル | 入力 | サンプル数（秒） | `fnv32` |
| --- | --- | ---: | --- |
| `audio_01_hello.wav` | Phase 1 自動 `hello` | `21,120`（2.64 s） | `0x5a83f922` |
| `audio_03_say_merii_kurisumasu.wav` | 対話 `say merii kurisumasu` | `11,920`（1.49 s） | `0x6b53ad7d` |

- `CHK 5M`〜`CHK 75M` の速度（起動からの平均）は `178,708〜186,412 insns/s`（0.5.0 の同じ区間は `198,386〜207,171 insns/s`）。

### 5. `tools/talk.py` の修正と自己テスト
- 入力した文字をその場で表示し（Backspace / `Ctrl-U` 対応）、基板から返るエコーと二重に表示しない `LocalLineEditor` と、正常終了・例外・シグナル終了時に端末設定を復元する `TerminalGuard` を組み込んだ。
- `python3 tools/talk.py --self-test` → **3/3 PASS**（音声受信＋重複除去、ローカルエコー＋Backspace＋重複除去、実 PTY での正常終了・例外・SIGTERM 時の端末復元）。

## 分かっている違いと制限（0.7.0 では直していない）
- 音声の受け渡し（`firmware/esp32s3/src/xnu_main.rs` の `verify_and_stream_audio`）: ゲストが渡す番地は、EL0 のページ表と RAM の範囲で検査します。読めない番地は止めずに 0 として読み、長さの上限は検査しません。同梱の PID 1 が渡す長さは、最大 24,576 サンプルです。
- `tools/talk.py`: 音声の見出しの `rate` が 0 や大きすぎる値だと、エラーで終了します。終わりの印が欠けると、次の印が来るまで文字を出しません。
- EL0 からの `HVC` は例外になりません。EL0 で未定義の命令を実行すると、例外にせずエミュレータが止まります（`crates/aarch64-core/src/exec.rs`）。

## 推測
- 0.5.0（`193,572 insns/s`）から 0.7.0（`176,034 insns/s`）への速度低下は、LZ4 追い出しが始まる前（`5M〜75M`）から生じているため、0.6.0/0.7.0 で追加した分岐処理等の影響の可能性があるが、個別のプロファイリングは行っていない（**未調査**）。

## まだ確かめていないこと
- 0.7.0 での複数回・USB の抜き差しでの再現性確認（本記録は `rst=Some(CoreUsbUart)` の 1 回のみ）。
- `publish/esp32-xnu/` 単独ビルドの `esp32xnu_all.bin` そのものを実機へ書き込んだ実行。
- 0.5.0 → 0.7.0 の速度低下の各要素ごとの寄与率（プロファイリング未実施）。
- タイマー割り込みが実時間どおりの時点で起きること。
