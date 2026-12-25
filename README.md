# esp32-xnu

ESP32-S3 上で自作の `#![no_std]` Rust 製 AArch64 インタプリタを動かし、XNU カーネル（`xnu-12377.121.6`, `RELEASE_ARM64_VMAPPLE`）の上で **自作の対話シェル（PID 1、`init/start.S`・`init/shell.c`・`init/synth.c`、MIT、`17,552 B`）を動かし、Mac のキーボード入力に文字で答え、声の波形を計算して Mac に送る所まで** 起動したプロジェクトです。声は Mac で再生します（基板から音は鳴りません）。
使った XNU は公開ソースに **27 本のパッチを当てて** 自分でビルドし、**PAC 命令を通常の命令に置き換えた** ものです（0.5.0 からパッチは増えていません）。PID 1 も `libSystem`・`dyld` を使わない自作の静的 `arm64` Mach-O です。

**macOS ではありません。** `launchd`・`dyld`・`libSystem`・GUI は動かしていません。
Apple が配布するカーネル、kext、KDK、IPSW は使っていません。ただし、XNU のビルド時に、Xcode 付属のコンパイラ用ライブラリ（`libclang_rt.cc_kext.a`）をカーネルにリンクします。XNU のソースツリーとバイナリは、このリポジトリに含みません。

![ESP32-S3 ILI9341 液晶表示（シリアル経由の RGB565 生ピクセルを PNG 化）](captures/talk_20261225_112753Z/lcd_01.png)

*上図は写真ではなく、ILI9341 に描画したのと同一の 320×240 RGB565 ピクセルをシリアルで送り出し、FNV-32 検証（`0x6dade9f7`）のうえで PNG 化した画像（2 倍拡大）です（ファームウェア 0.7.0、Phase 1 完了時と下部の波形表示）。*

## 実測値（ESP32-S3 実機、ファームウェア 0.7.0）
- **基板での確認は 1 回です**（`rst=Some(CoreUsbUart)`、電源の抜き差しや 3 回連続試験は未実施）。
- Phase 1（起動から `hello`/`help`/`uname`/`mem` 自動試験と `hello` 音声検証まで）:
  - 実行命令数: **`131,580,007` 命令**（PC 版と一致）
  - 照合: 500 万命令ごとの **26 か所** と最終値（`PC=0xFFFFFE0007A708D4`、`CHK=0x8A36AE4A85414201`、`prompts=5`、`rx=21`）が PC 版と一致
  - 所要時間: **約 12 分半**（`EMU=747,467 ms` / `WALL=750,140 ms`）。その前に行う液晶の初期化や PSRAM 検査（763 ms）は含みません
  - 実行速度: **毎秒約 17.6 万命令**（実測 `EMU 176,034 insns/s` / `WALL 175,407 insns/s`）
  - 音声検証: `hello` の 8 kHz 波形（21,120 サンプル、2.64 秒）の FNV-32 が **`0x5a83f922`** で、ホスト実行・PC 版・QEMU 11.2.0・ESP32-S3 実機すべて一致
- Phase 2（実機での対話入力）: 同じセッションで取得した `say merii kurisumasu` の音声も同梱しています（[`captures/talk_20261225_112753Z/`](captures/talk_20261225_112753Z/)）。

| ファイル | 入力 | サンプル数（長さ） | `fnv32` |
| --- | --- | ---: | --- |
| `audio_01_hello.wav` | Phase 1 自動 `hello` | `21,120`（2.64 秒） | `0x5a83f922` |
| `audio_03_say_merii_kurisumasu.wav` | 対話 `say merii kurisumasu` | `11,920`（1.49 秒） | `0x6b53ad7d` |

- 記録ファイル（0.7.0）: [`captures/talk_20261225_112753Z/`](captures/talk_20261225_112753Z/)（`session.log`、`lcd_01.png`、WAV 2 本。`session.log` は `--- ESP32XNU_LOG_BEGIN ---`〜`--- ESP32XNU_LOG_END ---` の区間のみを収録。詳細: [`docs/verification.md`](docs/verification.md)）
- 過去の記録（消さずに保存）:
  - 0.5.0（自作 PID 1 `hello from haruka_apps`、3 回連続合格）: [`captures/v0.5.0/`](captures/v0.5.0/) / [`docs/verification_0.5.0.md`](docs/verification_0.5.0.md)
  - 0.4.0（BSD 著作権行まで、3 回連続合格）: [`captures/v0.4.0/`](captures/v0.4.0/) / [`docs/verification_0.4.0.md`](docs/verification_0.4.0.md)

### 文字の打ち方
ブラウザー（esptool-js）の接続を切り、Mac のターミナルで `tools/talk.py` を起動します。

```bash
python3 tools/talk.py --out-dir third_party/talk_runs
```

- 接続時に DTR/RTS を操作しないため、**基板をリセットしません**。
- 打った文字はその場で画面に表示します（Backspace も見た目どおり消えます）。基板から返ってくるエコーとは重ねて二重に出しません。
- 終了は **`Ctrl-]`** です。正常終了・エラー・シグナル終了では、端末の設定を元に戻します（`kill -9` の強制終了は除きます）。
- 会話ログ（`session.log`）、イベント記録（`events.jsonl`）、液晶画像（`lcd_*.png`）、音声（`audio_*.wav`）を自動保存し、音声は Mac の `afplay` で再生します。同じフォルダをもう一度指定すると、前の記録は上書きされます。
- 受信中に基板との接続が乱れて音声の終わりの印が欠けると、次の印が来るまで文字が出なくなります。その時は `Ctrl-]` で終わり、起動し直してください。

### コマンド一覧
Phase 1 の自動試験が終わると、自由入力モードに切り替わり `> ` が出ます。

| コマンド | 動作 |
| --- | --- |
| `hello` | `hello, haruka_apps. I am Darwin 25.5.0 on ESP32-S3.`（`25.5.0` は `sysctl` の `kern.osrelease` から取得）を先に表示し、続けて `"hello, haruka apps. I am Darwin."` を音声合成 |
| `help` | 使えるコマンドの一覧を表示 |
| `uname` | `sysctl` から `kern.ostype`・`kern.osrelease`・`kern.version` を表示 |
| `mem` | `sysctl` から `total: 49152 KiB`（`hw.memsize`）・`usermem: 23392 KiB`（`hw.usermem`）を表示。取れない `free`・`wired` は `not available` と表示 |
| `say <romaji>` | **ローマ字を日本語として読み上げます**（英語のつづりには対応していません。`merii kurisumasu` や `konnichiwa` のように打ちます） |
| その他 | `unknown: <入力>` と表示 |

### 声の仕組み
- **波形は XNU の上の自作プログラム（PID 1、`init/synth.c`）が計算します。** 基板側のエミュレータでは作りません。浮動小数点や外部ライブラリを使わない純整数のフォルマント合成（8 kHz、16-bit LE モノラル）です。
- 文字の返事は波形計算を待たず先に出します。計算中は進捗に合わせて液晶下部に波形が水色→緑で伸びます。
- 計算が終わると制御シーケンス（OSC）で番地・長さ・FNV-32 を知らせ、エミュレータがゲスト RAM から読み出して Base64 で USB シリアル送信します。
- Mac 側の `tools/talk.py` が FNV-32 を検証し、WAV を保存して再生します。**ESP32-S3 基板から直接音は鳴りません。**

### 待ち時間の早送り
- 対話モード（Phase 2）では、XNU が入力待ちで `machine_idle()` に入った時、仮想時計を次の割り込み直前まで進める「アイドル早送り」を行い、キー応答を速くしています（Phase 1 の自動検証では使わず、PC 版との全チェックサム一致を維持します）。
- `machine_idle()` の番地は、`firmware/esp32s3/src/xnu_main.rs` の `MACHINE_IDLE_PC`（`0xFFFFFE000746A4CC`）に固定で書いてあります。自分でビルドしたカーネルで番地が違うと早送りは働かず、返事が遅くなります。
- `tools/make_demo_mp4.py` で液晶再現＋実機 WAV の動画（MP4、カメラ不使用）を作る時は、待ち時間を短縮し、動画の間ずっと、画面の右下に小さく「待ち時間は早送り」と表示します。

### メモリ（カーネルは 48 MiB と思っているが、実物は 8 MiB PSRAM）
XNU には **`hw.memsize = 49152 KiB`（48 MiB）**（`dram_size` 48 MiB / 物理アドレス空間 64 MiB）として見せていますが、**実物の RAM は ESP32-S3 内蔵の 8 MiB PSRAM（512 × 16 KiB ページ）だけ**です。カーネルの書き換えない部分は、フラッシュから直接読みます。SD カードは使いません。使っていないページを PSRAM 内で LZ4 圧縮しています（自作、MIT。`crates/vmapple-machine/src/lz4.rs`、`compressed_ram.rs`。公式 LZ4 と似ている所は [`NOTICE.md`](NOTICE.md) に記載）。

- PSRAM 配分: ホット非圧縮 **384 枠** ＋ 圧縮アリーナ **127 ページ** ＋ 一時スクラッチ **1 ページ**（計 512 ページ = 8 MiB）
- 実測ピーク（0.7.0）: **`415 / 512` ページ**（圧縮領域ピーク `489 KB` = 31 ページ）
- 入れ替え（0.7.0）: 書き出し **`545`**（全 0 破棄 `200` / Flash 一致破棄 `3` / LZ4 圧縮 `342` / 非圧縮 `0`）、読み戻し **`102`**（全 0 `6` / Flash `0` / LZ4 展開 `96` / 非圧縮 `0`）、コンパクション `0`
- 展開検証: LZ4 展開のたびに 64-bit FNV-1a ハッシュを照合し、**`96 / 96` 合格**（不一致なら即停止）

画面の `RO=0` は数えた値ではなく、固定の文字です。読み取り専用の領域に書き込むとその場で止まる作りなので、最後まで進んだ実行では必ず 0 です。

### 実行速度が 0.5.0 より下がった件
- **確かめた事実**: 1 秒あたりの命令数は、0.5.0 の **`193,572 insns/s`** から 0.7.0 の **`176,034 insns/s`** に下がりました。LZ4 の追い出しが始まる（80M 命令付近）前の `5M〜75M` 時点でも `178,708〜186,412 insns/s`（0.5.0 は `198,386〜207,171 insns/s`）でした（起動からの平均）。
- **理由**: **未調査** です。0.6.0/0.7.0 では EL0 特権命令トラップ、`SCTLR_EL1.SPINTMASK`、波形進捗の確認などを加えていますが、個別の負荷を測って切り分けてはいません。

### 正しさの確かめ方
2 段階で確かめます。実機と QEMU は、直接には比べていません。

1. **PC 版と QEMU 11.2.0**: `-icount shift=0,sleep=on` を使い、1 命令ずつ比べて **`136,020,689` 命令** すべてで `PC`・`SP`・`X0..X30` と `PSTATE`（`NZCV | DIT | UAO | PAN | ALLINT | SSBS | DAIF | EL | SPSel`、マスク `0xF1C0_33CF`）が一致しました。自動入力の `hello`/`help`/`uname`/`mem` と、`hello` の音声（`fnv32=0x5a83f922`）も一致しています。
2. **実機と PC 版**: 500 万命令ごとの 26 か所と最終値（`PC=0xFFFFFE0007A708D4`、`CHK=0x8A36AE4A85414201`）、`hello` の音声（`fnv32=0x5a83f922`）、圧縮の書き出し・読み戻し・展開検証の回数が一致しました（実機 1 回）。

1 の比較には、次の制限があります。

- `PSTATE` の `TCO`・`BTYPE` と、`V0..V31` は、1 命令ごとには比べていません。
- 乱数の種とタイマーの値は、QEMU と同じ値を与えています。タイマー割り込みに入る時点も、QEMU に合わせています（100 回）。
- キーボード入力の読み取り（`UARTDR` の値と、`UARTFR` の受信の有無 38 回）は、文字が届く時点が違うため、QEMU の値に合わせて続けています。
- `pacga` 命令（1,825 回実行）の結果の上位 32 ビットは、QEMU と計算方法が違うため、QEMU の値に置き換えて続けています。
- 比べた実行（`136,020,689` 命令、割り込み 100 回）と、実機で動かす実行（PC 版単体で `131,580,007` 命令）は、外部入力のタイミングと割り込み時点が違うため同じ物ではありません。

QEMU のプラグインとトレースは、このリポジトリに含みません。

## できないこと・本物と違うこと
実験用です。安全性が必要な用途には使わないでください。

- **macOS ではありません。** `launchd`・`dyld`・`libSystem`・GUI は動かしていません。動いているのは自作の静的プログラム（PID 1）だけです。
- **基板から直接音は鳴りません。** 音声は USB シリアル経由で Mac に送り、`tools/talk.py` が再生します。
- **`say` はローマ字のみ対応です。** 英語のつづりはそのまま読めません。
- **0.7.0 の基板確認は 1 回だけです**（`rst=Some(CoreUsbUart)`）。
- **乱数は安全な物ではありません。** 起動初期の乱数生成器を使い続けます（パッチ `0011`, `0012`）。種は `tools/pack_xnu_qemu.py` の固定値なので、起動するたびに同じ乱数になり予測できます。
- **コード署名と AMFI の確認は、本物と同じ働きをしません。** trust cache の初期化を飛ばし（`0013`）、AMFI の代わりに最小のスタブを登録し（`0023`）、起動引数 `allow_static_exec` で静的実行ファイルを許可しています（`0022`）。ad-hoc 署名の PID 1 が、そのまま動きます。
- **EL0（ユーザー側）とカーネルの分離は、まだ完全ではありません。** EL0 からの `ERET` や特権レジスタの読み書きは例外になりますが、`HVC` は例外にならず、未定義の命令ではエミュレータごと止まります。信頼できないプログラムを動かさないでください。
- **PAC 命令を通常の命令に置き換えています。** `tools/pack_xnu_qemu.py` が `pac*`/`aut*`/`xpac*` を `nop` に、`braa`/`blraa`/`retaa` などを `br`/`blr`/`ret` に 1:1 で置換します（計 **80,717 命令**: `nop` 52,056 / `br` 901 / `blr` 12,066 / `ret` 15,694 / `eret` 0）。残した `pacga` 17 命令は鍵を使わない独自計算なので、改ざん検出の働きはありません。
- **ルートは認証していません。** `rd=md0` の RAM ディスクを、本物かどうか確かめずに `mockfs` でマウントします（`0018`〜`0020`, `0025`）。
- **時計は本物の時刻ではありません。** 実行した命令の数で進み、割り込みを待つ間は次の割り込みの時刻まで飛ばします。XNU が時計（`IORTC`）を待つ処理も飛ばしています（`0027`）。
- **バナーの日時は、0.7.0 のカーネルをリンクした日時ではありません。** 前の版の `BUILD/` に続けてビルドしたため、XNU の `version.c` が作り直されず、最初にビルドした時の `Fri Dec 25 04:45:40 UTC 2026` のままです。

## 使った基板と液晶・配線
- 基板: FREENOVE ESP32-S3 WROOM v1.2（N16R8: 240 MHz 32-bit デュアルコア、SRAM 512 KB、Octal PSRAM 8 MB、Flash 16 MB）
- 液晶: ILI9341（320×240、SPI2）

| ILI9341 | ESP32-S3 |
| --- | --- |
| SCK | GPIO41 |
| MOSI | GPIO42 |
| DC | GPIO2 |
| RESET | GPIO1 |
| CS | GPIO3 |
| LED / VCC | 3V3 |
| GND | GND |

## 必要な物
- Apple シリコンの Mac と Xcode（ビルドを確かめた版は 27.3）
- Homebrew の Python 3（`/opt/homebrew/bin/python3`）。別の場所にある場合は `PYTHON=/path/to/python3 bash scripts/build_xnu_b.sh` にします
- [rustup](https://rustup.rs/) で入れた Rust と、ESP32 用の Rust（手順 4 で入れます）
- Chrome か Edge（手順 6 の書き込みに使います）
- `ffmpeg`（手順 7 でデモ動画を作る時だけ使います）
- 上の基板と液晶、USB ケーブル

## ビルドと書き込みの手順
コマンドはすべて、このリポジトリの一番上のフォルダで実行します。

### 1. XNU をビルドする
ソースは必ず `git clone` で取ってください。ZIP などを展開した物には、パッチが当たりません。

```bash
git clone --depth 1 -b xnu-12377.121.6 https://github.com/apple-oss-distributions/xnu third_party/xnu-b
git clone --depth 1 -b xnu-8796.141.3 https://github.com/apple-oss-distributions/xnu third_party/xnu-a
git clone --depth 1 -b AvailabilityVersions-155 https://github.com/apple-oss-distributions/AvailabilityVersions third_party/xnu-deps-b/src/AvailabilityVersions
git clone --depth 1 -b libdispatch-1542.0.4 https://github.com/apple-oss-distributions/libdispatch third_party/xnu-deps-b/src/libdispatch
git clone --depth 1 -b libpthread-539.100.4 https://github.com/apple-oss-distributions/libpthread third_party/xnu-deps-b/src/libpthread-539.100.4
bash scripts/build_xnu_b.sh
```

- `xnu-a` は、`EXTERNAL_HEADERS/TrustCache` のヘッダーだけを使います。
- `libpthread-539.100.4` は、パッチ `0016` でカーネル側（`libpthread_kern.a`）を静的リンクするために使います。
- バナーには、最初にビルドした日時と `haruka_apps` が入ります（`BUILD/` を残して続けてビルドすると、日時は変わりません）。環境変数 `KERNEL_BUILD_DATE` と `XNU_BUILDER` で変えられます。

### 2. 自作 PID 1（対話シェル＋音声合成）とフラットイメージを作る
```bash
bash init/build_init.sh third_party/meas/b_64m/init
python3 tools/pack_xnu_qemu.py --profile b \
  --kernel third_party/xnu-b/BUILD/obj/RELEASE_ARM64_VMAPPLE/kernel.release.vmapple \
  --out-dir third_party/meas/b_64m --ram-mb 64 \
  --cmdline "debug=0xc serial=3 cpus=1 keepsyms=1 -noprogress rd=md0 allow_static_exec" \
  --ramdisk third_party/meas/b_64m/init
```

### 3. PC 版で起動し、照合用の表を作る
```bash
cargo run --release -p esp32xnu-pc -- --boot --compressed \
  --hot-frames 384 --sparse-pool-mb 8 --stop-at prompts:5 \
  --auto-cmd "hello\n" --auto-cmd "help\n" --auto-cmd "uname\n" --auto-cmd "mem\n" \
  --checkpoint-interval 5000000 --max-insns 200000000 \
  --meas-dir third_party/meas/b_64m \
  --emit-s3-config firmware/esp32s3/src/xnu_layout.rs
```

`firmware/esp32s3/src/xnu_layout.rs` を、自分のカーネルの値で上書きします。自分でビルドしたカーネルは日時などが違うので、命令数やチェックサムは上の実測値と同じになるとは限りません。この手順を飛ばすと、実機は照合に失敗して止まることがあります。

### 4. ESP32-S3 のファームウェアをビルドする
初めての場合は、先に ESP32 用の Rust を入れます。

```bash
cargo install espup --locked
espup install
```

ビルドします（`--remap-path-prefix` は、自分の Mac のフォルダ名を成果物に残さないためです）。

```bash
. "$HOME/export-esp.sh"
(cd firmware/esp32s3 && \
  RUSTFLAGS="-C link-arg=-nostartfiles --remap-path-prefix=$HOME=~ --remap-path-prefix=$(cd ../.. && pwd)=." \
  cargo +esp build --release --bin esp32xnu)
```

### 5. 書き込み用の .bin を作る
ブートローダーは、[espflash](https://github.com/esp-rs/espflash) 4.7.0 に入っている物（ESP-IDF、Apache-2.0）を取ってきます。

```bash
mkdir -p firmware/esp32s3/build
curl -fL -o firmware/esp32s3/build/esp32s3-bootloader.bin \
  https://raw.githubusercontent.com/esp-rs/espflash/v4.7.0/espflash/resources/bootloaders/esp32s3-bootloader.bin
python3 tools/make_esp32s3_image.py \
  --elf firmware/esp32s3/target/xtensa-esp32s3-none-elf/release/esp32xnu \
  --bootloader firmware/esp32s3/build/esp32s3-bootloader.bin \
  --partitions firmware/esp32s3/partitions_xnu.csv \
  --extra-part 0x110000:third_party/meas/b_64m/kernel_mem.bin \
  --out-app third_party/s3_images/esp32xnu_app.bin \
  --out-all third_party/s3_images/esp32xnu_all.bin
```

**できた `.bin` は XNU を含みます。公開したり、リポジトリに入れたりしないでください。**

### 6. 基板に書き込む
> **注意:** 基板のフラッシュ（16 MB）の先頭から、ほぼ全体を上書きします。基板に今入っているプログラムとデータは消え、元に戻せません。

1. Chrome か Edge で [esptool-js](https://espressif.github.io/esptool-js/) を開き、`Connect` を押して基板を選びます。
2. `Flash Address` に `0x0` を入れ、`File` で `third_party/s3_images/esp32xnu_all.bin` を選びます。`Flash Mode`・`Flash Frequency`・`Flash Size` は `keep` にします。
3. `Program` を押します。終わったら、基板の USB を抜き差しします。

### 7. 対話・音声再生・ログ保存を行う
ブラウザーの接続を切り、ほかの USB シリアル機器を外してから実行します。

```bash
python3 tools/talk.py --out-dir third_party/talk_runs
```

`talk.py` で保存したフォルダから、液晶再現＋実機音声のデモ動画（MP4、カメラ不使用）を作ることもできます。

```bash
python3 tools/make_demo_mp4.py third_party/talk_runs --out demo.mp4
```

### まだ確かめていないこと
- 0.5.0 → 0.7.0 の速度低下（`193,572` → `176,034 insns/s`）の個別の原因切り分け（未調査）
- 0.7.0 での複数回・USB の抜き差しでの再現性確認（本記録は `CoreUsbUart` 起動の 1 回のみ）
- `publish/esp32-xnu/` 単独ビルドの `esp32xnu_all.bin` そのものを実機へ書き込んだ実行（今回の実機 `.bin` は、同じソースをパッケージ名だけ違う親フォルダでビルドした物）
- タイマー割り込みが実時間どおりの時点で起きること

## ライセンスと元にしたもの
| 対象 | ライセンス |
| --- | --- |
| 自分で書いたコード（`crates/`, `firmware/esp32s3/src/`, `init/`, `scripts/`, `tools/`） | MIT（[`LICENSE`](LICENSE)） |
| XNU 向けパッチ（`patches/xnu-12377.121.6/`） | APSL 2.0（[`APPLE_LICENSE`](patches/xnu-12377.121.6/APPLE_LICENSE)） |
| `firmware/esp32s3/patches/xtensa-lx-rt/`（esp-rs のコードに修正を加えた物） | MIT / Apache-2.0（同じフォルダの `LICENSE-MIT`, `LICENSE-APACHE`） |

次のコードを元にした所があります。どのファイルかと、元の著作権表示は [`NOTICE.md`](NOTICE.md)、ライセンス全文は [`LICENSES/`](LICENSES/) にあります。

- [`elkir0/darwintv`](https://github.com/elkir0/darwintv)（MIT、パッチは APSL 2.0）
- [`blacktop/darwin-xnu-build`](https://github.com/blacktop/darwin-xnu-build)（MIT）
- [`esp-rs/espflash`](https://github.com/esp-rs/espflash)（MIT / Apache-2.0）
- [`esp-rs/esp-hal`](https://github.com/esp-rs/esp-hal)（MIT / Apache-2.0）
- [`dhepper/font8x8`](https://github.com/dhepper/font8x8)（パブリックドメイン）
- [`harukaappscreate/esp32-x68k`](https://github.com/harukaappscreate/esp32-x68k)（MIT、同じ作者）

公開しているログ・画像・音声からは、MAC アドレス、シリアルポート名、Mac のユーザー名、フォルダ名を除いてあります。
