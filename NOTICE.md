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

## 独自に書いた主要部品（MIT License）
- `crates/aarch64-core`, `crates/vmapple-machine`, `crates/esp32xnu-pc`: `#![no_std]`（`aarch64-core`, `vmapple-machine`）で外部依存ゼロの独自実装
- `crates/vmapple-machine/src/lz4.rs`: 標準 LZ4 ブロック形式の仕様に合わせて書いた `#![no_std]` 実装（外部クレート不使用、64-bit FNV-1a ページハッシュと全 0 判定を含む）。公式 LZ4 と似ている所は、下の「似ている所がある他のプロジェクト」に書いた
- `crates/vmapple-machine/src/compressed_ram.rs`: 8 MiB PSRAM 内 LZ4 圧縮スパース RAM（コンパクション、全 0・Flash 一致ページ破棄、展開毎チェックサム検証付き）
- `init/init.S`, `init/build_init.sh`: 外部ライブラリ・`dyld`・Apple 配布バイナリを一切使わない静的 `arm64` Mach-O の PID 1（0.5.0 最小版、`elkir0/darwintv` の `tools/init` は仕組みのみ参考にし、コードは写していない。0.7.0 でも参照用として保持）
- `init/start.S`, `init/shell.c`, `init/synth.h`, `init/synth.c`, `init/build_init.sh`: 外部ライブラリ・`dyld`・Apple 配布バイナリを一切使わない静的 `arm64` Mach-O の PID 1 対話シェルおよび純整数フォルマント音声合成器（8 kHz 16-bit モノラル、浮動小数点不使用。SAM、MacinTalk、eSpeak、既存の Klatt 合成や音素表は写さずに独自実装）
- `tools/talk.py`: リセットなしの USB シリアル対話クライアント（ローカルエコー・端末復元・波形検証・WAV 保存・Mac 再生・LCD PNG 保存）
- `tools/make_demo_mp4.py`: カメラ不使用の LCD 再現＋実機 WAV 合成による MP4 生成スクリプト

## XNU 向けパッチ（APSL 2.0）
`patches/xnu-12377.121.6/` の **27 本**は、KDK なしで `RELEASE_ARM64_VMAPPLE` をビルドし（`0001`〜`0010`）、kext なしで BSD の著作権行まで起動し（`0011`〜`0015`）、さらに `mockfs` と自作 PID 1（`hello from haruka_apps`）まで起動する（`0016`〜`0027`）ための、XNU の変更です。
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
| `0016` | 同 `patches/0022`（`libpthread-539.100.4` カーネル側の静的リンク） |
| `0017` | 同 `patches/0023`（暗号 kext 不在時の TCP Fast Open 無効化） |
| `0018` | 同 `patches/0024`（`MOCKFS` 有効化とビルド修正） |
| `0019` | 同 `patches/0027`（LP64 / 16 KiB 向け `mockfs` ショートカット無効化） |
| `0020` | 同 `patches/0025`（`rd=md*` 未認証 RAM ディスクルート許可） |
| `0021` | 同 `patches/0026`（カーネル内蔵 SHA-256 フォールバック） |
| `0022` | 同 `patches/0028`（`allow_static_exec` 起動引数） |
| `0023` | 同 `patches/0029`（最小 AMFI スタブ） |
| `0024` | 同 `patches/0031`（kext なしでの `IOResourceMatched` キー記録） |
| `0025` | 同 `patches/0032`（`VMAPPLE` 内蔵 `IOPlatformExpert` の登録） |
| `0027` | 同 `patches/0018`（`IOKitInitializeTime()` の 30 秒 `IORTC` 待ちスキップ） |

`0026`（`IOMedia` kext 不在時の `IOService::publishHiddenMedia()` NULL ガード）は、`elkir0/darwintv` にない修正です。同じ目的の修正は [dipa-studio/ios-sweet](https://github.com/dipa-studio/ios-sweet) の `0022` にもありますが、書き方は違います。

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
- 割り込み・例外に入る時に `NZCV` / `UAO` / `DIT` を 0 にし、`FEAT_NMI` 広告時は `SCTLR_EL1.SPINTMASK`（bit 62）に応じて `PSTATE.ALLINT` を設定すること、および EL0 からの特権システムレジスタ・`ERET` で未定義命令例外を発生させること（`exec.rs` の `enter_el1_exception` / `take_el0_undef`）
- `AT S1E1R`/`W`/`RP`/`WP` および `AT S1E0R`/`W` の結果（`PAR_EL1`）の決まったビット（`mmu.rs`）
- GIC の初期値（`gicv3.rs`）

`pacga` の計算は QEMU とは別の、独自の式です（鍵を使わない掛け算と回転）。比較の時は、上位 32 ビットを QEMU の値に置き換えて続けています（`crates/esp32xnu-pc`）。

比較に使ったプラグインとトレースデータは、このリポジトリに含みません。

## 参考にした資料（コードのコピーなし）
- [apple-oss-distributions/xnu](https://github.com/apple-oss-distributions/xnu)（APSL 2.0）
- [Cosmo/pectin](https://github.com/Cosmo/pectin)（MIT）
- [paulneja/Waiti-Linux](https://github.com/paulneja/Waiti-Linux)（GPLv3、考え方のみ参考）
- [QEMU](https://www.qemu.org/)（GPLv2、上のとおり動作の比較に使用）

## 似ている所がある他のプロジェクト
公開されているソースと機械的に照合し、並べて読んだ結果です。文字どおりの写しは見つかっていませんが、似ている所があるため、著作権表示とライセンス全文を載せます。

### 公式 LZ4（`crates/vmapple-machine/src/lz4.rs`）
圧縮側で一致を探す流れ（ハッシュの定数 `2654435761`、見つからない時に歩幅を広げる手順、一致の後の `ip - 2` の登録）と、`MFLIMIT`、`LASTLITERALS`、`find_match_attempts`（古い版 `r117` の `findMatchAttempts`）などの名前が、[lz4/lz4](https://github.com/lz4/lz4) の `lib/lz4.c` と似ています。

```text
Copyright (c) Yann Collet. All rights reserved.

BSD 2-Clause License (http://www.opensource.org/licenses/bsd-license.php)

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

    * Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.
    * Redistributions in binary form must reproduce the above
copyright notice, this list of conditions and the following disclaimer
in the documentation and/or other materials provided with the
distribution.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

### ios-sweet（`init/init.S`, `init/start.S`）
`sp` をそろえる 3 命令（`init/init.S` と `init/start.S`）と、`/dev/console` を開いて書き、`SYS_select` で待ち続ける流れ（`init/init.S`）が、[dipa-studio/ios-sweet](https://github.com/dipa-studio/ios-sweet) の `tools/sweet-init.S` と似ています。

```text
MIT License

Copyright (c) 2026 dipa-studio

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## ビルド時に取得するもの（同梱しない）
`third_party/`, `target/`, `firmware/esp32s3/build/` に置かれ、`.gitignore` の対象です。

- `apple-oss-distributions/xnu`（`xnu-12377.121.6`、および `EXTERNAL_HEADERS/TrustCache` 用の `xnu-8796.141.3`）: APSL 2.0
- `apple-oss-distributions/AvailabilityVersions`: リポジトリ全体のライセンスファイルはなく、一部のファイルに APSL 2.0 の表示がある
- `apple-oss-distributions/libdispatch`: Apache-2.0
- `apple-oss-distributions/libpthread`（`libpthread-539.100.4`）: リポジトリ全体のライセンスファイルはなく、`kern/kern_support.c`, `kern/kern_synch.c` などに APSL 2.0 の表示がある（`kern/kern_init.c` は著作権表示だけ）
- Xcode 付属の `libclang_rt.cc_kext.a`: XNU のビルド時にカーネルへリンクする
- `esp32s3-bootloader.bin`（ESP-IDF の 2 段目ブートローダー、espflash 4.7.0 に同梱の物）: Apache-2.0
- Rust のクレート（`firmware/esp32s3/Cargo.lock`）: MIT、Apache-2.0、ISC など

できた `.bin` は XNU とこれらのコードを含むため、配布しないでください。
