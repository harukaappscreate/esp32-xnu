# NOTICE

自分で書いたコードは MIT License です（`LICENSE`、Copyright (c) 2026 haruka_apps）。
`patches/xnu-12377.121.6/` の XNU 向けパッチは、Apple Public Source License 2.0（APSL 2.0）です。
Apple が配布するバイナリ（カーネル、kext、KDK、IPSW、launchd、dyld など）と、XNU のソースツリーは含みません。

## 他のプロジェクトのコードを元にした所

| このリポジトリのファイル | 元にしたもの | 元の著作権表示 | ライセンス |
| --- | --- | --- | --- |
| `scripts/build_xnu_b.sh` | [elkir0/darwintv](https://github.com/elkir0/darwintv) の `scripts/build-xnu.sh`, `scripts/xnu/deps.sh`, `scripts/apply-patches.sh` | Copyright (c) 2026 DarwinTV contributors | MIT（`LICENSES/DarwinTV-MIT.txt`） |
| `tools/pack_xnu_qemu.py` の `AdtNode`、`build_adt`、起動引数 | [elkir0/darwintv](https://github.com/elkir0/darwintv) の `tools/adt/adt.py` | Copyright (c) 2026 DarwinTV contributors | MIT（`LICENSES/DarwinTV-MIT.txt`） |
| `tools/make_esp32s3_image.py` のイメージ作成部分 | [esp-rs/espflash](https://github.com/esp-rs/espflash) の `espflash/src/image_format/idf.rs`, `image_format/mod.rs`, `target/esp32s3.rs` | Copyright (c) 2022-2025 The Espflash Project Developers | MIT OR Apache-2.0 のうち MIT（`LICENSES/espflash-MIT.txt`） |
| `firmware/esp32s3/src/xnu_main.rs` の `map_flash_xip` | [esp-rs/esp-hal](https://github.com/esp-rs/esp-hal) の `esp-hal/src/psram/esp32s3.rs`（`map_psram` の ROM 関数宣言と呼び出し手順） | Copyright 2021 esp-rs | MIT OR Apache-2.0 のうち MIT（`LICENSES/esp-hal-MIT.txt`） |
| `firmware/esp32s3/src/font.rs` の字形 | [dhepper/font8x8](https://github.com/dhepper/font8x8) の `font8x8_basic.h`（各バイトのビットの並びを逆にした物） | Daniel Hepper。Marcel Sondaar と IBM のパブリックドメインのフォントに基づく | パブリックドメイン |
| `firmware/esp32s3/patches/xtensa-lx-rt/` | [esp-rs/esp-hal](https://github.com/esp-rs/esp-hal) の `xtensa-lx-rt` 0.23.0。`src/lib.rs` の `Reset` を 1 つの `cfg_global_asm!` にまとめた | Copyright 2021 esp-rs | MIT OR Apache-2.0（同じフォルダの `LICENSE-MIT`, `LICENSE-APACHE`） |
| `firmware/esp32s3/` の ILI9341 初期化、USB-Serial-JTAG ログ、PSRAM・ビルド設定、`tools/make_esp32s3_image.py` のパーティション表 | [harukaappscreate/esp32-x68k](https://github.com/harukaappscreate/esp32-x68k)（同じ作者） | Copyright (c) 2026 haruka_apps | MIT（`LICENSE`） |

## XNU 向けパッチ（APSL 2.0）
`patches/xnu-12377.121.6/` の 15 本は、KDK なしで `RELEASE_ARM64_VMAPPLE` をビルドし（`0001`〜`0010`）、kext なしで BSD の著作権行まで起動する（`0011`〜`0015`）ための、XNU の変更です。
ライセンス全文は、同じフォルダの `APPLE_LICENSE` です。変更した日付、内容、告知は、各パッチの先頭に書いてあります。

次のパッチは、他のプロジェクトのパッチを元にしています。

| パッチ | 元にしたもの |
| --- | --- |
| `0003` | [blacktop/darwin-xnu-build](https://github.com/blacktop/darwin-xnu-build) の `patches/26.0/define_esr_ec_pac_fail_unconditionally.patch`, `patches/26.0/disable_bti_vmapple.patch` |
| `0004`（エンタイトルメント名の定義） | 同 `patches/15.0/entitlements.patch` |
| `0005` | [elkir0/darwintv](https://github.com/elkir0/darwintv) の `patches/0008` |
| `0006`, `0007` | 同 `patches/0009` |
| `0008` | 同 `patches/0009`, `patches/0010` |
| `0010` | 同 `patches/0012`, `patches/0013` |
| `0011` | 同 `patches/0020` |
| `0012` | 同 `patches/0017` |
| `0013` | 同 `patches/0018` |
| `0014` | 同 `patches/0019` |
| `0015` | 同 `patches/0016` |

- blacktop/darwin-xnu-build: Copyright (c) 2023-2025 blacktop、MIT（`LICENSES/darwin-xnu-build-MIT.txt`）
- elkir0/darwintv: Copyright (c) 2026 DarwinTV contributors、XNU 向けのパッチは APSL 2.0

## XNU の定数と構造体の並び
次のファイルは、XNU と話すために、公開ヘッダーの数値とフィールドの並びに合わせています。コードは写していません。

| ファイル | 合わせた XNU のヘッダー |
| --- | --- |
| `tools/pack_xnu_qemu.py` | `EXTERNAL_HEADERS/mach-o/loader.h`, `EXTERNAL_HEADERS/mach-o/fixup-chains.h`, `pexpert/pexpert/arm64/boot.h`, `pexpert/pexpert/device_tree.h` |
| `tools/qemu_boot_stub.S` | `osfmk/arm64/hv_hvc.h` |

## QEMU（GPLv2）との関係
`crates/aarch64-core`, `crates/vmapple-machine`, `crates/esp32xnu-pc` は独自に書いた実装で、QEMU のコードは写していません。
QEMU は PC 上で外部のプログラムとして動かし、結果を 1 命令ずつ比べるために使いました。比べられるように、次の値と動作は QEMU に合わせています。

- ID レジスタとキャッシュ情報レジスタの値、`FPCR` のトラップ有効化ビットを書けなくすること（`sysreg.rs`）
- 割り込みに入る時に `NZCV` を 0 にすること（`exec.rs` の `take_fiq`）
- `AT S1E1R` の結果（`PAR_EL1`）の決まったビット（`mmu.rs`）
- GIC の初期値（`gicv3.rs`）

`pacga` の計算は QEMU とは別の、独自の式です（鍵を使わない掛け算と回転）。比較の時は、上位 32 ビットを QEMU の値に置き換えて続けています（`crates/esp32xnu-pc`）。

比較に使ったプラグインとトレースデータは、このリポジトリに含みません。

## 参考にした資料（コードのコピーなし）
- [apple-oss-distributions/xnu](https://github.com/apple-oss-distributions/xnu)（APSL 2.0）
- [Cosmo/pectin](https://github.com/Cosmo/pectin)（MIT）
- [paulneja/Waiti-Linux](https://github.com/paulneja/Waiti-Linux)（GPLv3、考え方のみ参考）
- [QEMU](https://www.qemu.org/)（GPLv2、上のとおり動作の比較に使用）

## ビルド時に取得するもの（同梱しない）
`third_party/`, `target/`, `firmware/esp32s3/build/` に置かれ、`.gitignore` の対象です。

- `apple-oss-distributions/xnu`（`xnu-12377.121.6`、および `EXTERNAL_HEADERS/TrustCache` 用の `xnu-8796.141.3`）: APSL 2.0
- `apple-oss-distributions/AvailabilityVersions`: リポジトリ全体のライセンスファイルはなく、一部のファイルに APSL 2.0 の表示がある
- `apple-oss-distributions/libdispatch`: Apache-2.0
- Xcode 付属の `libclang_rt.cc_kext.a`: XNU のビルド時にカーネルへリンクする
- `esp32s3-bootloader.bin`（ESP-IDF の 2 段目ブートローダー、espflash 4.7.0 に同梱の物）: Apache-2.0
- Rust のクレート（`firmware/esp32s3/Cargo.lock`）: MIT、Apache-2.0、ISC など

できた `.bin` は XNU とこれらのコードを含むため、配布しないでください。
