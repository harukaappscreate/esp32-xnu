# esp32-xnu

ESP32-S3 上で自作の `#![no_std]` Rust 製 AArch64 インタプリタを動かし、XNU カーネル（`xnu-12377.121.6`, `RELEASE_ARM64_VMAPPLE`）の上で **自作の小さなプログラム（PID 1、`init/init.S`、MIT、33 KiB）を動かし、`/dev/console` に `hello from haruka_apps` と表示する所まで** 起動したプロジェクトです。
使った XNU は公開ソースに **27 本のパッチを当てて** 自分でビルドし、**PAC 命令を通常の命令に置き換えた** ものです。PID 1 も `libSystem`・`dyld` を使わない自作の静的 `arm64` Mach-O です。

**macOS ではありません。** `launchd`・`dyld`・`libSystem`・シェル・GUI は動かしていません。`hello from haruka_apps` の出力を検出した所で、エミュレータ側が実行を止めます。
Apple が配布するカーネル、kext、KDK、IPSW は使っていません。ただし、XNU のビルド時に、Xcode 付属のコンパイラ用ライブラリ（`libclang_rt.cc_kext.a`）をカーネルにリンクします。XNU のソースツリーとバイナリは、このリポジトリに含みません。

![ESP32-S3 ILI9341 液晶表示（シリアル経由の RGB565 生ピクセルを PNG 化）](captures/run2_lcd_2x.png)

*上図は写真ではなく、ILI9341 に描画したのと同一の 320×240 RGB565 ピクセルをシリアルで送り出し、FNV-32 検証のうえで PNG 化した画像（2 倍拡大）です（ファームウェア 0.5.0、2 回目 `usb_power_cycle`）。*

## 実測値（ESP32-S3 実機、ファームウェア 0.5.0）
- 実行命令数: **`128,108,014` 命令**（XNU の最初の命令から `hello from haruka_apps` の改行まで、タイマー割り込み 89 回）
- 所要時間: **約 11 分 4 秒**（`EMU=661,809〜661,810 ms` / `WALL=663,587 ms`）。その前に行う液晶の初期化や PSRAM 検査（763 ms）は含みません
- 実行速度: **毎秒約 19.4 万命令**（実測 `EMU 193,572 insns/s` / `WALL 193,053 insns/s`）
- 照合: 500 万命令ごとの **25 か所** と最終値（`PC=0xFFFFFE0007A708D4`、`CHK=0x7661ED3BC5E0283B`）が PC 版と一致
- 再現性: **3 回連続合格**（SD カード不使用）

| 回 | 起動のしかた | `rst=` | 命令数 | チェックポイント | `EMU`（`insns/s`） | `WALL`（`insns/s`） | 液晶 `fnv32` |
| --- | --- | --- | ---: | --- | --- | --- | --- |
| 1 | 初回起動（書き込み後） | `Some(ChipPowerOn)` | `128,108,014` | `25/25 OK` | `661,809 ms`（`193,572`） | `663,587 ms`（`193,053`） | `0x831ec08c` |
| 2 | USB の抜き差し | `Some(ChipPowerOn)` | `128,108,014` | `25/25 OK` | `661,810 ms`（`193,572`） | `663,587 ms`（`193,053`） | `0x63dde5d6` |
| 3 | シリアルからのリセット | `Some(CoreUsbUart)` | `128,108,014` | `25/25 OK` | `661,810 ms`（`193,572`） | `663,587 ms`（`193,053`） | `0x8a76ae64` |

- 記録ファイル（0.5.0）: [`captures/run1_log.txt`](captures/run1_log.txt)〜[`run3_log.txt`](captures/run3_log.txt)、[`captures/run1_lcd.png`](captures/run1_lcd.png)〜[`run3_lcd.png`](captures/run3_lcd.png)、[`run1_lcd_2x.png`](captures/run1_lcd_2x.png)〜[`run3_lcd_2x.png`](captures/run3_lcd_2x.png)（詳細: [`docs/verification.md`](docs/verification.md)）
- 0.4.0 の記録（BSD 著作権行まで、消さずに保存）: [`captures/v0.4.0/`](captures/v0.4.0/) / [`docs/verification_0.4.0.md`](docs/verification_0.4.0.md)

### PSRAM 内の LZ4 圧縮（SD カードなし）
書き込み発生ページは合計 825 ページ（13,200 KiB）で 8 MiB PSRAM（512 × 16 KiB ページ）を超えるため、**SD カードは使わず、PSRAM の中で LZ4 圧縮** しています（自作、MIT。`crates/vmapple-machine/src/lz4.rs`、`compressed_ram.rs`。公式 LZ4 と似ている所は [`NOTICE.md`](NOTICE.md) に書いてあります）。

- PSRAM 配分: ホット非圧縮 **384 枠** ＋ 圧縮アリーナ **127 ページ** ＋ 一時スクラッチ **1 ページ**（計 512 ページ = 8 MiB）
- 実測ピーク: **`415 / 512` ページ**（圧縮領域ピーク `485 KB` = 31 ページ）
- 入れ替え（全 3 回一致）: 書き出し **`531`**（全 0 破棄 `185` / Flash 一致破棄 `3` / LZ4 圧縮 `343` / 非圧縮 `0`）、読み戻し **`90`**（全 0 `5` / Flash `0` / LZ4 展開 `85` / 非圧縮 `0`）、コンパクション `0`
- 展開検証: LZ4 展開のたびに 64-bit FNV-1a ハッシュを照合し、**`85 / 85` 合格**（不一致なら即停止）

画面の `RO=0` は数えた値ではなく、固定の文字です。読み取り専用の領域に書き込むとその場で止まる作りなので、最後まで進んだ実行では必ず 0 です。

### 実行速度が 0.4.0 より下がった件
- **確かめた事実**: 1 秒あたりの命令数は、0.4.0 の **`256,704 insns/s`** から 0.5.0 の **`193,572 insns/s`** に下がりました。なお、LZ4 の追い出しが始まる（80M 命令付近）前の `5M〜75M` 時点のログでも `198,386〜207,171 insns/s` でした（0.4.0 の同じ区間は `247,187〜264,062 insns/s`。どちらも起動からの平均）。
- **理由**: **未調査** です。0.5.0 では `CompressedSparseRam`（LRU 管理）だけでなく、EL0・Stage-1 MMU 権限チェック等の変更も同時に加えており、各変更の負荷を個別に測って切り分けてはいません。LRU 管理の負荷が主因と考えるのは、現時点では **推測** です。

### `fnv32` が 3 回とも違う理由
`fnv32` は、液晶に描画した 320×240 RGB565 生ピクセル（76,800 画素、LE 153,600 バイト）全体の FNV-1a 32-bit ハッシュです。**シリアル転送で画像が壊れていないかを確かめるための値** です。

- 1 回目と 2 回目は、画面内の `EMU=` の値が `661809ms` と `661810ms` で 1 ms 違います。
- 2 回目と 3 回目は、画面 2 行目の `rst=` が `Some(ChipPowerOn)` と `Some(CoreUsbUart)` で違います。

画面の文字が変わるため `fnv32` は 3 回とも異なって正常です。ゲスト CPU の実行結果が一致していることは、`CHK=25/25 OK` と最終チェックサム（`0x7661ED3BC5E0283B`）で確かめています。

### 正しさの確かめ方
2 段階で確かめます。実機と QEMU は、直接には比べていません。

1. **PC 版と QEMU 11.2.0**: `-icount shift=0,sleep=on` を使い、1 命令ずつ比べて **`127,568,670` 命令** すべてで `PC`・`SP`・`X0..X30` と、`PSTATE` のうち `NZCV`・`DIT`・`UAO`・`PAN`・`ALLINT`・`SSBS`・`DAIF`・`EL`・`SPSel`（マスク `0xF1C0_33CF`）が一致しました。
2. **実機と PC 版**: 500 万命令ごとの 25 か所と最終値で、全レジスタ（`V0..V31` を含む）のチェックサムが一致し、圧縮の書き出し・読み戻し・展開検証の回数も一致しました（3 回連続合格）。

1 の比較には、次の制限があります。

- `PSTATE` の `TCO`・`BTYPE` と、`V0..V31` は、1 命令ごとには比べていません。
- 乱数の種とタイマーの値は、QEMU と同じ値を与えています。タイマー割り込みに入る時点も、QEMU に合わせています（88 回）。
- `pacga` 命令（1,115 回実行）の結果の上位 32 ビットは、QEMU と計算方法が違うため、QEMU の値に置き換えて続けています。
- 比べた実行（`127,568,670` 命令、割り込み 88 回）と、実機で動かす実行（PC 版単体で `128,108,014` 命令、割り込み 89 回）は、タイマー割り込みの入る時点が違うため同じ物ではありません。

QEMU のプラグインとトレースは、このリポジトリに含みません。

## できないこと・本物と違うこと
実験用です。安全性が必要な用途には使わないでください。

- **macOS ではありません。** `launchd`・`dyld`・`libSystem`・シェル・GUI は動かしていません。動いているのは、自作の小さな静的プログラム（PID 1、`hello from haruka_apps` を出して待機するだけ）です。
- **乱数は安全な物ではありません。** 起動初期の乱数生成器を使い続けます（パッチ `0011`, `0012`）。種は `tools/pack_xnu_qemu.py` の固定値なので、起動するたびに同じ乱数になり予測できます。
- **コード署名と AMFI の確認は、本物と同じ働きをしません。** trust cache の初期化を飛ばし（`0013`）、AMFI の代わりに最小のスタブを登録し（`0023`）、起動引数 `allow_static_exec` で静的実行ファイルを許可しています（`0022`）。だれが署名したか分からない ad-hoc 署名の PID 1 が、そのまま動きます。
- **EL0（ユーザー側）とカーネルの分離は不完全です。** メモリの権限は確かめますが、EL0 から特権命令（システムレジスタの読み書き、`ERET` など）を実行しても例外にならず、そのまま動きます（`crates/aarch64-core/src/exec.rs`）。信頼できないプログラムを動かさないでください。
- **PAC 命令を通常の命令に置き換えています。** `tools/pack_xnu_qemu.py` が `pac*`/`aut*`/`xpac*` を `nop` に、`braa`/`blraa`/`retaa` などを `br`/`blr`/`ret` に 1:1 で置換します（計 **80,717 命令**: `nop` 52,056 / `br` 901 / `blr` 12,066 / `ret` 15,694 / `eret` 0）。残した `pacga` 17 命令は鍵を使わない独自計算なので、改ざん検出の働きはありません。
- **ルートは認証していません。** `rd=md0` の RAM ディスクを、本物かどうか確かめずに `mockfs` でマウントします（`0018`〜`0020`, `0025`）。
- **時計は本物の時刻ではありません。** 実行した命令の数で進み、割り込みを待つ間は次の割り込みの時刻まで飛ばします。XNU が時計（`IORTC`）を待つ処理も飛ばしています（`0027`）。
- **バナーの日時は、0.5.0 のカーネルをリンクした日時ではありません。** 前の版の `BUILD/` に続けてビルドしたため、XNU の `version.c` が作り直されず、最初にビルドした時の `Fri Dec 25 04:45:40 UTC 2026` のままです。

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

### 2. 自作 PID 1 とフラットイメージを作る
```bash
bash init/build_init.sh third_party/meas/b_64m/init
python3 tools/pack_xnu_qemu.py --profile b \
  --kernel third_party/xnu-b/BUILD/obj/RELEASE_ARM64_VMAPPLE/kernel.release.vmapple \
  --out-dir third_party/meas/b_64m --ram-mb 64 \
  --cmdline "debug=0xc serial=1 cpus=1 keepsyms=1 -noprogress rd=md0 allow_static_exec" \
  --ramdisk third_party/meas/b_64m/init
```

### 3. PC 版で起動し、照合用の表を作る
```bash
cargo run --release -p esp32xnu-pc -- --boot --compressed \
  --hot-frames 384 --sparse-pool-mb 8 --stop-at hello \
  --checkpoint-interval 5000000 --max-insns 200000000 \
  --meas-dir third_party/meas/b_64m \
  --emit-s3-config firmware/esp32s3/src/xnu_layout.rs
```

`firmware/esp32s3/src/xnu_layout.rs` を、自分のカーネルの値で上書きします。`--stop-at hello` と `--compressed --hot-frames 384` を必ず付けてください。自分でビルドしたカーネルは日時などが違うので、命令数やチェックサムは上の実測値と同じになるとは限りません。この手順を飛ばすと、実機は照合に失敗して止まることがあります。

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

### 7. ログと画面を取り出す（しなくてもよい）
ブラウザーの接続を切り、ほかの USB シリアル機器を外してから実行します。1 回に約 11 分かかるため `--boot-timeout 900` を指定します。

```bash
python3 tools/capture_s3_powercycles.py --watch-hybrid \
  --powercycles 1 --serial-resets 1 --boot-timeout 900 \
  --out-dir third_party/s3_runs
```

`*_log.txt` は MAC アドレスやポート名を伏せた物、`*_raw.txt` は伏せる前の物です。`*_raw.txt` は公開しないでください。保存済みのログからは、`tools/export_serial_artifacts.py` で取り出せます。

### まだ確かめていないこと
- 0.4.0 → 0.5.0 の速度低下（`256,704` → `193,572 insns/s`）の個別の原因切り分け（未調査）
- 0.5.0 の「USB の抜き差しのみ」での 3 回連続試験（本記録は初回起動 1 回、USB の抜き差し 1 回、シリアルからのリセット 1 回）
- `hello from haruka_apps` より先の実行（シェル・キー入力）
- タイマー割り込みが正しい時点で起きること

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

公開しているログと画像からは、MAC アドレス、シリアルポート名、Mac のユーザー名、フォルダ名を除いてあります。
