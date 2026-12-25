# esp32-xnu

ESP32-S3 上で自作の `#![no_std]` Rust 製 AArch64 インタプリタを動かし、XNU カーネルを **BSD の著作権行（`Copyright (c) 1982, 1986, 1989, 1991, 1993`）を出力する所まで** 起動したプロジェクトです。
使った XNU は、公開ソース（`xnu-12377.121.6`, `RELEASE_ARM64_VMAPPLE`）に **15 本のパッチを当てて** 自分でビルドし、**PAC 命令を通常の命令に置き換えた** ものです。

**macOS が動くわけではありません。** BSD の著作権行の出力を検出した所で、エミュレータ側が実行を止めます。`init`・`launchd`・`dyld`・GUI は動かしていません。
Apple が配布するカーネル、kext、KDK、IPSW は使っていません。ただし、XNU のビルド時に、Xcode 付属のコンパイラ用ライブラリ（`libclang_rt.cc_kext.a`）をカーネルにリンクします。XNU のソースツリーとバイナリは、このリポジトリに含みません。

![ESP32-S3 ILI9341 液晶表示（シリアル経由の RGB565 生ピクセルを PNG 化）](captures/run3_lcd_2x.png)

*上図は写真ではなく、ILI9341 に描画したのと同一の 320×240 RGB565 ピクセルをシリアルで送り出し、FNV-32 検証のうえで PNG 化した画像（2 倍拡大）です（ファームウェア 0.4.0、`run3`）。*

## 実測値（ESP32-S3 実機、ファームウェア 0.4.0）
- 実行命令数: **`92,194,616` 命令**（XNU の最初の命令から BSD 著作権行の改行まで、タイマー割り込み 33 回）
- 所要時間: **約 5 分 59 秒**（`EMU=359,147 ms` / `WALL=359,845 ms`）。XNU の最初の命令から BSD 著作権行までの時間で、その前に行う液晶の初期化や PSRAM 検査（763 ms）は含みません
- 実行速度: **毎秒約 25.7 万命令**（実測 `256,704 insns/s`）
- 再現性: **3 回連続成功**（**電源の抜き差し 1 回、シリアルからのリセット 2 回**。使用 PSRAM `431/512` ページ = `6,896 KiB`、SD カード不要）
- 記録ファイル: [`captures/run1_log.txt`](captures/run1_log.txt)〜[`run3_log.txt`](captures/run3_log.txt)、[`captures/run1_lcd.png`](captures/run1_lcd.png)〜[`run3_lcd.png`](captures/run3_lcd.png)（詳細: [`docs/verification.md`](docs/verification.md)）

ログの `RO_ERR=0` は数えた値ではなく、固定の文字です。読み取り専用の領域に書き込むとその場で止まる作りなので、最後まで進んだ実行では必ず 0 です。

### 正しさの確かめ方
2 段階で確かめます。実機と QEMU は、直接には比べていません。

1. **PC 版と QEMU 11.2.0**: 1 命令ずつ比べ、`92,069,242` 命令すべてで `PC`・`SP`・`X0..X30` と、`PSTATE` のうち `NZCV`・`PAN`・`DAIF`・`EL`・`SPSel` が一致しました。
2. **実機と PC 版**: 500 万命令ごとの 18 か所と最後の 1 か所で、全レジスタ（`V0..V31` を含む）のチェックサムが一致しました（最終値 `0xF6B058E0F72AC629`、3 回連続成功）。

1 の比較には、次の制限があります。

- `PSTATE` の `SSBS`・`UAO`・`DIT` と、`V0..V31` は、1 命令ごとには比べていません。
- 乱数の種とタイマーの値は、QEMU と同じ値を与えています。タイマー割り込みに入る時点も、QEMU に合わせています（29 回）。割り込みが正しい時点で起きることは、この比較では確かめられません。
- `pacga` 命令（296 回実行）の結果の上位 32 ビットは、QEMU と計算方法が違うため、QEMU の値に置き換えて続けています。
- 比べた実行（`92,069,242` 命令、割り込み 29 回）と、実機で動かす実行（PC 版の単体起動で `92,194,616` 命令、割り込み 33 回）は、同じ物ではありません。タイマー割り込みの入る時点が違うためです。

QEMU のプラグインとトレースは、このリポジトリに含みません。

## PAC 命令の扱い
暗号学的な PAC（Pointer Authentication）の署名・検証はエミュレートしておらず、**PAC 命令を通常の命令に置き換えた XNU を使っています**。
`tools/pack_xnu_qemu.py` が、実行セクション内の `pac*`/`aut*`/`xpac*` を `nop` に、`braa`/`blraa`/`retaa` などを `br`/`blr`/`ret` に 1:1 で置換します（計 80,423 命令: `nop` 51,937 / `br` 899 / `blr` 11,940 / `ret` 15,647 / `eret` 0）。
`pacga` の 17 命令は残し、エミュレータが独自の計算で答えます。鍵を使わない計算なので、**改ざんを見つける働きはありません**。

## 使う前に知っておいてほしいこと
実験用です。安全性が必要な用途には使わないでください。

- **乱数は安全ではありません。** 起動初期の乱数生成器を使い続けます（パッチ `0011`, `0012`）。種は `tools/pack_xnu_qemu.py` に書いた固定の値なので、同じイメージなら起動するたびに同じ乱数になり、予測できます。
- **コード署名の確認に使う trust cache の初期化を飛ばしています**（パッチ `0013`）。
- **XNU から見える時計は、本物の時刻ではありません。** 実行した命令の数で進み、割り込みを待つ間は、次の割り込みの時刻まで飛ばします。
- **バナーの日時は、0.4.0 のカーネルを再リンクした日時ではありません。** XNU の `makedefs/MakeInc.kernel` では `version.c` が `config/version.c.template`・`newvers.pl`・`xnuVersion` の変更時にのみ再生成されるため、パッチ `0011`〜`0015` を当てて既存の `BUILD/` へ増分ビルドした際は 0.2.2 と同じ `Fri Dec 25 04:45:40 UTC 2026` のまま再リンクされました（クリーンビルドすると新しい日時になります）。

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
- Homebrew の Python 3（`/opt/homebrew/bin/python3`）。別の場所にある場合は、手順 1 の最後を `PYTHON=/path/to/python3 bash scripts/build_xnu_b.sh` にします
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
bash scripts/build_xnu_b.sh
```

- `xnu-a` は、`EXTERNAL_HEADERS/TrustCache` のヘッダーだけを使います。
- `AvailabilityVersions-157.2` と `libdispatch-1542.100.32`（macOS 26.5 の組み合わせ）は、ビルドが通ることまで確認。実機では未確認。
- バナーには、ビルドした日時と `haruka_apps` が入ります。環境変数 `KERNEL_BUILD_DATE` と `XNU_BUILDER` で変えられます。

### 2. フラットイメージを作る
chained fixups を解決し、PAC 命令を置き換えます。

```bash
python3 tools/pack_xnu_qemu.py --profile b \
  --kernel third_party/xnu-b/BUILD/obj/RELEASE_ARM64_VMAPPLE/kernel.release.vmapple \
  --out-dir third_party/meas/b_64m --ram-mb 64
```

### 3. PC 版で起動し、照合用の表を作る
```bash
cargo run --release -p esp32xnu-pc -- --boot --sparse \
  --stop-at bsd --checkpoint-interval 5000000 --max-insns 100000000 \
  --meas-dir third_party/meas/b_64m \
  --emit-s3-config firmware/esp32s3/src/xnu_layout.rs
```

`firmware/esp32s3/src/xnu_layout.rs` を、自分のカーネルの値で上書きします。自分でビルドしたカーネルは日時などが違うので、命令数やチェックサムは上の実測値と同じになるとは限りません。この手順を飛ばすと、実機は照合に失敗して止まることがあります。

`--stop-at bsd` は必ず付けてください。付けないと、最初のバナー行までの表になり、実機は途中で `TIMEOUT` と表示して止まります。`BOOT TIMEOUT` と出た時は、`--max-insns` を増やします。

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
ブラウザーの接続を切り、ほかの USB シリアル機器を外してから実行します。表示に従って USB を 3 回抜き差しします。1 回に数分かかります（既定では 10 分まで待ちます）。

```bash
python3 tools/capture_s3_powercycles.py --watch-powercycles 3 --out-dir third_party/s3_runs
```

`--watch-powercycles 3` の代わりに `--watch-hybrid` を付けると、電源の抜き差し 1 回と、シリアルからのリセット 2 回で測ります。

`*_log.txt` は MAC アドレスやポート名を伏せた物、`*_raw.txt` は伏せる前の物です。`*_raw.txt` は公開しないでください。保存済みのログからは、`tools/export_serial_artifacts.py` で取り出せます。

### まだ確かめていないこと
- 0.4.0 の「電源の抜き差しのみ」での 3 回連続試験（本記録は電源の抜き差し 1 回、シリアルからのリセット 2 回）
- `AvailabilityVersions-157.2` と `libdispatch-1542.100.32` でビルドしたカーネルの実機での起動（ビルドが通ることまで確認）
- BSD の著作権行より先の実行（ユーザー空間、`init`・シェルなど）
- タイマー割り込みが正しい時点で起きること
- 割り込みに入る時、QEMU は `PSTATE` の `UAO` と `DIT` を 0 に戻しますが、0.4.0 は戻しません（`crates/aarch64-core/src/exec.rs` の `take_fiq`）。次の版で直す
- `FPCR` のビット 13（`EBF`）は、ID レジスタでは対応と答えるのに、0.4.0 は書き込みを捨てます（`crates/aarch64-core/src/sysreg.rs`）。次の版で直す

## ライセンスと元にしたもの
| 対象 | ライセンス |
| --- | --- |
| 自分で書いたコード（`crates/`, `firmware/esp32s3/src/`, `scripts/`, `tools/`） | MIT（[`LICENSE`](LICENSE)） |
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
