# 検証記録（ESP32-S3 / PC / QEMU）

ファームウェア 0.2.2 での記録です。PC 版と QEMU は 1 命令ずつ、実機と PC 版は 16 か所のチェックサムと最終値で比べました。実機と QEMU は、直接には比べていません。

## 確かめたこと

### 1. 対象カーネルと PAC 命令の扱い
- 対象: `xnu-12377.121.6`（`RELEASE_ARM64_VMAPPLE`, `arm64e`, `RC_DARWIN_KERNEL_VERSION=25.5.0`）
- 実機検証したイメージの依存タグ: `AvailabilityVersions-155`、`libdispatch-1542.0.4`、`xnu-8796.141.3`（`EXTERNAL_HEADERS/TrustCache` のみ）
- `AvailabilityVersions-157.2` と `libdispatch-1542.100.32`（macOS 26.5 の組み合わせ）は、別フォルダで `scripts/build_xnu_b.sh` が通ること（`undefined symbols: 0`）まで確認。実機では未確認。
- ビルド時指定（`scripts/build_xnu_b.sh`）: KDK なし（Xcode 付属の `libclang_rt.cc_kext.a` はリンク）、`XNU_BUILDER=haruka_apps`、`KERNEL_BUILD_DATE`（UTC）、`KERNEL_BUILD_OBJROOT=xnu-12377.121.6/RELEASE_ARM64_VMAPPLE`、`-ffile-prefix-map`
- 出力バナー全文:
  ```text
  Darwin Kernel Version 25.5.0: Fri Dec 25 04:45:40 UTC 2026; haruka_apps:xnu-12377.121.6/RELEASE_ARM64_VMAPPLE
  ```
- **PAC 命令の置換**: `tools/pack_xnu_qemu.py --strip-pac` が `LC_DYLD_CHAINED_FIXUPS`（64,299 件: `auth=34,373`, `unauth=29,926`）を解決し、実行セクション内の PAC 署名・検証・認証付き分岐命令 **80,374 個** を 1:1 で非 PAC 命令（`nop=51,905`, `br=898`, `blr=11,933`, `ret=15,638`）に置換しています（`pacga` 17 個は保持）。
- QEMU トレース全 1,686,170 命令中で実際に実行された PAC 命令は `0` 回、`pacga` も `0` 回（`VMAPPLE_PAC_*` HVC 3 回＋`HVC32_OEM_UID` 1 回はいずれも `x0 = 0` を返す）。QEMU のプラグインとトレースは、このリポジトリに含みません。

### 2. PC 版と QEMU 11.2.0 の 1 命令ロックステップ検証
- 比較項目: `PC`、`SP`、`PSTATE`（`0xF040_03CF`: `NZCV|PAN|DAIF|EL|SPSel`、一過性の BTI `BTYPE` ビット `[11:10]` のみ除外）、`X0..X30`、当方 MMU 経由でフェッチした 32-bit 命令コード
- 乱数種（ADT `/chosen/random-seed`, 256 B）と `CNTVCT_EL0` 読出し値（全 21 回）は同一値を供給
- 結果:
  - `--lockstep`（`mask_pac=false`）: **1,686,170 / 1,686,170 (100%)**, 食い違い `0`, `pac_masked_diffs=0`
  - `--lockstep --mask-pac`（`mask_pac=true`）: **1,686,170 / 1,686,170 (100%)**, 食い違い `0`, `pac_masked_diffs=0`
- 単体起動（トレースなし、`VirtualTimer` のみ）:
  - `FlatRam`・`SparseBootRam` ともに `1,686,170` 命令、10 万命令ごとの全レジスタチェックサム（`PC`, `SP`, `PSTATE`, `X0..X30`, `V0..V31` の FNV-1a 64-bit）16/16 および最終チェックサム `0x98BC7168E1052DFF` が一致

### 3. ESP32-S3 実機構成（SD カードなし）
- ブートローダー: `espflash v4.7.0` 同梱 `esp32s3-bootloader.bin`（`20,592 B`、SHA-256 `4f155bdc907bf7e8d3d5b2847806c7be2142e6deb7991a81e332ceb548f08840`、`ESP-IDF v6.1-829-g9a97f6c54ec`）を実機で検証済み
- パーティション（`firmware/esp32s3/partitions_xnu.csv`）: `factory` `0x10000` (1 MiB, アプリ本体)、`xnu_img` `0x110000` (14.5 MiB, `kernel_mem.bin` 14,761,984 B)
- フラッシュ XIP マッピング: `cache_dbus_mmu_set` で 64 KiB × 226 ページを読み取り専用マップし、先頭マジック・エントリ命令・末尾付近 `boot_args` を検証
- 読み取り専用領域の書き込み検出: `__TEXT`, `__TEXT_EXEC`, `__KLD`, `__LAST`, `__LINKINFO`, `__LINKEDIT`（4 統合範囲）への書込みは黙って捨てず、その場で停止して `PC`/`VA`/`PA`/`sz`/`VAL` を表示（`__DATA_CONST` と `__LASTDATA_CONST` は XNU が起動初期に書き込むため PSRAM CoW 対象）
- PSRAM 使用量: `SparseBootRam` で 104 / 512 ページ（1,664 KiB、`cow=83`, `zero=21`）

### 4. ESP32-S3 実機結果（電源抜き差し 3 回連続、`rst=Some(ChipPowerOn)`）
| 回 | 命令数 | チェックサム | 最終チェックサム | `EMU` 時間 (`insns/s`) | `WALL` 時間 (`insns/s`) | `RO_ERR` | 液晶 `fnv32` |
|---:|---:|---|---|---:|---:|---:|---|
| 1 | 1,686,170 | 16/16 OK | `0x98BC7168E1052DFF` | 6,415 ms (262,825) | 6,436 ms (261,977) | 0 | `0x7bb98df7` |
| 2 | 1,686,170 | 16/16 OK | `0x98BC7168E1052DFF` | 6,415 ms (262,825) | 6,436 ms (261,980) | 0 | `0x14f0d287` |
| 3 | 1,686,170 | 16/16 OK | `0x98BC7168E1052DFF` | 6,415 ms (262,825) | 6,436 ms (261,978) | 0 | `0xf1ea6b47` |

`EMU`・`WALL` は、XNU の最初の命令からバナーまでの時間です（その前の液晶の初期化と PSRAM 検査 773 ms は含みません）。`RO_ERR=0` は数えた値ではなく固定の文字です。読み取り専用領域への書き込みがあればその場で停止するため、最後まで進んだ実行では必ず 0 です。

保存データ: `captures/run1_log.txt`〜`run3_log.txt`、`captures/run1_lcd.png`〜`run3_lcd.png`、`captures/run3_lcd_2x.png`（シリアル経由の 320×240 RGB565 生ピクセルを FNV-32 検証して PNG 化した画像。写真・動画は未使用）。

## まだ確かめていないこと
- バナー出力より先の実行（割り込み配送、ユーザー空間、`init`・シェル・キー入力）
- SD カードを併用した場合の長時間動作と書き込み量
- PAC 命令を置き換えない生 `arm64e` バイナリの実行
- `AvailabilityVersions-157.2` と `libdispatch-1542.100.32` でビルドしたカーネルの実機での実行（ビルドが通ることまで確認）
