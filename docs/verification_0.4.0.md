# 検証記録（ESP32-S3 / PC / QEMU）

カーネル、PC 版、QEMU、ESP32-S3 実機（4 章）の記録は、すべて 0.4.0 の物です。

PC 版と QEMU は 1 命令ずつ、実機と PC 版は一定の命令数ごとのチェックサムと最終値で比べます。実機と QEMU は、直接には比べていません。

## 確かめたこと

### 1. 対象カーネル
- 対象: `xnu-12377.121.6`（`RELEASE_ARM64_VMAPPLE`, `arm64e`, `RC_DARWIN_KERNEL_VERSION=25.5.0`）、パッチ `0001`〜`0015`
- 依存タグ: `AvailabilityVersions-155`、`libdispatch-1542.0.4`、`xnu-8796.141.3`（`EXTERNAL_HEADERS/TrustCache` のみ）。0.2.2・0.4.0 ともに同じ組み合わせです。
- `AvailabilityVersions-157.2` と `libdispatch-1542.100.32`（macOS 26.5 の組み合わせ）は、0.2.2 の時に、別フォルダで `scripts/build_xnu_b.sh` が通ること（`undefined symbols: 0`）まで確認。実機では未確認。
- ビルド時指定（`scripts/build_xnu_b.sh`）: KDK なし（Xcode 付属の `libclang_rt.cc_kext.a` はリンク）、`XNU_BUILDER=haruka_apps`、`KERNEL_BUILD_DATE`（UTC）、`KERNEL_BUILD_OBJROOT=xnu-12377.121.6/RELEASE_ARM64_VMAPPLE`、`-ffile-prefix-map`
- 出力した行:
  ```text
  Darwin Kernel Version 25.5.0: Fri Dec 25 04:45:40 UTC 2026; haruka_apps:xnu-12377.121.6/RELEASE_ARM64_VMAPPLE
  vm_page_bootstrap: 2076 free pages, 932 wired pages
  Copyright (c) 1982, 1986, 1989, 1991, 1993
  ```
- バナーの日時がパッチ `0011`〜`0015` 適用前の 0.2.2 と同じなのは、XNU の `makedefs/MakeInc.kernel` のルールで `$(OBJPATH)/version.c` が `config/version.c.template`・`newvers.pl`・`xnuVersion` にしか依存しておらず、既存の `BUILD/` への増分ビルド時に再生成されなかったためです（クリーンビルドすれば新しい日時になります）。
- `tools/pack_xnu_qemu.py` が `LC_DYLD_CHAINED_FIXUPS` 64,673 件を解決し、PAC の署名・検証・認証付き分岐命令 **80,423 個**（`nop` 51,937 / `br` 899 / `blr` 11,940 / `ret` 15,647 / `eret` 0）を、1:1 で PAC を使わない命令に置き換えています（`pacga` 17 個は保持）。

### 2. BSD の著作権行までに越えた停止箇所
| 停止箇所 | 対処 |
|---|---|
| `IODTGetICellCounts` の NULL 参照 | `tools/pack_xnu_qemu.py` の `gic` ノードに `interrupt-controller` と `#interrupt-cells = 3` を追加 |
| `read_random`（`prng_funcs.refresh` が NULL） | パッチ `0011` |
| `crypto_random_kmem_ctx_size`（`g_crypto_funcs` が NULL） | パッチ `0012` |
| `image4 interface not available` | パッチ `0013` |
| `Unable to find driver for this platform: "apple,vmapple"` | パッチ `0014` |
| `zone 0 isn't in the zone_array` | パッチ `0015` |

### 3. PC 版の検証

#### QEMU 11.2.0 との 1 命令ごとの比較
- 結果: **92,069,242 / 92,069,242 命令が一致**（`mask_pac=false`, `pac_masked_diffs=0`, `pacga_synced=296`, `fiqs=29`）
- 比べた物: `PC`、`SP`、`X0..X30`、メモリーから読んだ 32-bit の命令コード、`PSTATE` のうち `NZCV`・`PAN`・`DAIF`・`EL`・`SPSel`（マスク `0xF040_03CF`）
- **比べていない物**: `PSTATE` の `SSBS`・`UAO`・`DIT`・`TCO`・`BTYPE`、`V0..V31`、`FPCR`/`FPSR`、`ELR_EL1`/`SPSR_EL1` などのシステムレジスタ、メモリーの中身（後で `X0..X30` や分岐に影響すれば、違いとして現れます）
- **QEMU に合わせた物**: 乱数の種（ADT `/chosen/random-seed`, 256 B）、タイマーの読み出し値、タイマー割り込み（FIQ）に入る時点（29 回）、`pacga` の結果の上位 32 ビット（296 回。両方とも下位 32 ビットが 0 で、上位が 0 でないことを確かめてから置き換え）

#### PC 版だけでの起動（`VirtualTimer`、1 命令で 1 進む時計）
- `FlatRam`・`SparseBootRam` ともに `92,194,616` 命令、割り込み 33 回で著作権行に到達。500 万命令ごとの全レジスタチェックサム（`PC`, `SP`, `PSTATE`, `X0..X30`, `V0..V31` の FNV-1a 64-bit）18/18 と、最終値 `0xF6B058E0F72AC629`（`PC=0xFFFFFE0007A6BA98`）が一致
- `SparseBootRam` の使用量: 431 / 512 ページ（6,896 KiB、`cow=128`, `zero=303`）、読み取り専用領域への書き込み 0
- 実機の照合に使う `firmware/esp32s3/src/xnu_layout.rs` は、この実行から作った値です

#### 命令数が 3 通りある理由
| 実行 | 著作権行までの命令数 | 割り込み |
|---|---:|---:|
| QEMU（計測プラグイン） | 95,122,748 | 31（EL1 の例外ベクタに入った回数） |
| QEMU（1 命令ごとの比較に使った実行） | 92,069,242 | 29 |
| PC 版だけでの起動（実機の照合値） | 92,194,616 | 33 |

タイマー割り込みの入る時点が実行ごとに違うため、命令数も変わります。

#### 比較で見つけて直した誤り
- `BFM`（`BFXIL`）で、残すべき上位ビットの扱いが抜けていた（`exec.rs`）
- `AT S1E1R` が失敗した時の `PAR_EL1` のビット 11 が抜けていた（`mmu.rs`）
- `simd.rs` の使っていない計算が、デバッグビルドで桁あふれしていた

#### ユニットテスト
`cargo test --release`: `aarch64-core` 6/6、`vmapple-machine` 4/4

### 4. ESP32-S3 実機
#### 構成（SD カードなし）
- ブートローダー: `espflash v4.7.0` 同梱 `esp32s3-bootloader.bin`（`20,592 B`、SHA-256 `4f155bdc907bf7e8d3d5b2847806c7be2142e6deb7991a81e332ceb548f08840`、`ESP-IDF v6.1-829-g9a97f6c54ec`）を 0.2.2 の実機で検証済み
- パーティション（`firmware/esp32s3/partitions_xnu.csv`）: `factory` `0x10000` (1 MiB, アプリ本体)、`xnu_img` `0x110000` (14.5 MiB, `kernel_mem.bin` は 0.4.0 で 14,778,368 B)
- フラッシュ XIP マッピング: `cache_dbus_mmu_set` で 64 KiB × 226 ページを読み取り専用マップし、先頭マジック・エントリ命令・末尾付近 `boot_args` を検証
- 読み取り専用領域の書き込み検出: `__TEXT`, `__TEXT_EXEC`, `__KLD`, `__LAST`, `__LINKINFO`, `__LINKEDIT`（4 統合範囲）への書込みは黙って捨てず、その場で停止して `PC`/`VA`/`PA`/`sz`/`VAL` を表示（`__DATA_CONST` と `__LASTDATA_CONST` は XNU が起動初期に書き込むため PSRAM CoW 対象）

#### 結果
実機で試した `.bin` は、同じソースをパッケージ名だけ違う親フォルダ（`esp32mac-sdbench` / `esp32mac-xnu`）でビルドした物です。

次の表は、ファームウェア 0.4.0 の BSD 著作権行までの記録です（**電源の抜き差し 1 回、シリアルからのリセット 2 回**、PSRAM `431 / 512` ページ = `6,896 KiB`、`cow=128`、`z=303`、`fiq=33`）。

| 回 | 起動方法 | `rst=` | 命令数 | チェックサム | 最終チェックサム | `EMU` 時間 (`insns/s`) | `WALL` 時間 (`insns/s`) | `RO_ERR` | 液晶 `fnv32` |
|---:|---|---|---:|---|---|---:|---:|---:|---|
| 1 | 電源の抜き差し | `Some(ChipPowerOn)` | 92,194,616 | 18/18 OK | `0xF6B058E0F72AC629` | 359,147 ms (256,704) | 359,845 ms (256,205) | 0 | `0x10df1b08` |
| 2 | シリアルからのリセット | `Some(CoreUsbUart)` | 92,194,616 | 18/18 OK | `0xF6B058E0F72AC629` | 359,147 ms (256,704) | 359,845 ms (256,205) | 0 | `0x4e99d2e2` |
| 3 | シリアルからのリセット | `Some(CoreUsbUart)` | 92,194,616 | 18/18 OK | `0xF6B058E0F72AC629` | 359,147 ms (256,704) | 359,845 ms (256,205) | 0 | `0x4e99d2e2` |

`EMU`・`WALL` は、XNU の最初の命令から、止めた行までの時間です（その前の液晶の初期化と PSRAM 検査 763 ms は含みません）。`RO_ERR=0` は数えた値ではなく固定の文字です。読み取り専用領域への書き込みがあればその場で停止するため、最後まで進んだ実行では必ず 0 です。液晶の `fnv32` が 1 回目と 2・3 回目で異なるのは、2 行目の `rst=Some(...)` の文字数差によるものです。

保存データ: `captures/v0.4.0/run1_log.txt`〜`run3_log.txt`、`captures/v0.4.0/run1_lcd.png`〜`run3_lcd.png`、`captures/v0.4.0/run3_lcd_2x.png`（シリアル経由の 320×240 RGB565 生ピクセルを FNV-32 検証して PNG 化した画像。写真・動画は未使用）。どれも 0.4.0 の物です。

## まだ確かめていないこと
- 0.4.0 の「電源の抜き差しのみ」での 3 回連続試験（本記録は電源の抜き差し 1 回、シリアルからのリセット 2 回）
- BSD の著作権行より先の実行（ユーザー空間、`init`・シェル・キー入力）
- タイマー割り込みが正しい時点で起きること（QEMU との比較では、時点を QEMU に合わせている）
- SD カードを併用した場合の長時間動作と書き込み量
- PAC 命令を置き換えない生 `arm64e` バイナリの実行
- `AvailabilityVersions-157.2` と `libdispatch-1542.100.32` でビルドしたカーネルの実機での実行

## 分かっている違い（次の版で直す）
- 割り込みに入る時、QEMU は `PSTATE` の `UAO` と `DIT` を 0 に戻しますが、0.4.0 は戻しません（`exec.rs` の `take_fiq`）。どちらも 1 命令ごとの比較の対象外なので、比較では見つかりません。
- `FPCR` のビット 13（`EBF`）は、`ID_AA64ISAR1_EL1` では対応と答えるのに、0.4.0 は書き込みを捨てます（`sysreg.rs`）。
