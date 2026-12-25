# 検証記録（0.5.0: 自作 PID 1 `hello from haruka_apps`）

カーネル、PC 版、QEMU、ESP32-S3 実機の記録は 0.5.0 の物です。
0.4.0（BSD 著作権行まで）の記録は [`verification_0.4.0.md`](verification_0.4.0.md) と [`captures/v0.4.0/`](../captures/v0.4.0/) にそのまま残してあります。

## 確かめたこと

### 1. 対象カーネルと自作 PID 1
- 対象: `xnu-12377.121.6`（`RELEASE_ARM64_VMAPPLE`, `arm64e`, `RC_DARWIN_KERNEL_VERSION=25.5.0`）、パッチ `0001`〜`0027`（27 本）
- 依存タグ: `AvailabilityVersions-155`、`libdispatch-1542.0.4`、`libpthread-539.100.4`（カーネル側静的リンク `libpthread_kern.a`）、`xnu-8796.141.3`（`EXTERNAL_HEADERS/TrustCache` のみ）
- ビルド時指定（`scripts/build_xnu_b.sh`）: KDK なし（Xcode 付属の `libclang_rt.cc_kext.a` はリンク）、`XNU_BUILDER=haruka_apps`、`KERNEL_BUILD_DATE`（UTC）、`KERNEL_BUILD_OBJROOT=xnu-12377.121.6/RELEASE_ARM64_VMAPPLE`、`-ffile-prefix-map`
- 起動引数: `debug=0xc serial=1 cpus=1 keepsyms=1 -noprogress rd=md0 allow_static_exec`
- 自作 PID 1（`init/init.S`, MIT, `33,584 B`）: `libSystem`・`dyld` 不使用の静的 `arm64` Mach-O（`-Wl,-adhoc_codesign`）。`sp` を 16 バイト境界に揃え、`/dev/console` へ `hello from haruka_apps\n` を書いて `SYS_select` で待機する。
- `tools/pack_xnu_qemu.py`: `LC_DYLD_CHAINED_FIXUPS` 64,815 件（`auth=34,822`, `unauth=29,993`）を解決し、PAC 命令 **80,717 個**（`nop` 52,056 / `br` 901 / `blr` 12,066 / `ret` 15,694 / `eret` 0）を 1:1 で非 PAC 命令に置換（`pacga` 17 個は保持）。`init` は 16 KiB 境界で RAM ディスク（49,152 B）として末尾に配置。
- 出力した主な行:
  ```text
  Darwin Kernel Version 25.5.0: Fri Dec 25 04:45:40 UTC 2026; haruka_apps:xnu-12377.121.6/RELEASE_ARM64_VMAPPLE
  vm_page_bootstrap: 2071 free pages, 937 wired pages
  Copyright (c) 1982, 1986, 1989, 1991, 1993
  hello from haruka_apps
  ```
  バナーの日時は、0.5.0 のカーネルをリンクした日時ではありません。前の版の `BUILD/` に続けてビルドしたため、`version.c` が作り直されていません。

### 2. BSD 著作権行〜PID 1 までに追加したパッチ（`0016`〜`0027`）
| パッチ | 役割 |
| --- | --- |
| `0016` | `libpthread-539.100.4` カーネル側を `libpthread_kern.a` として静的リンクし、`pthread_start()` を呼ぶ |
| `0017` | `g_crypto_funcs == NULL` 時に TCP Fast Open を無効化 |
| `0018`, `0019` | `SOC_IS_VIRTUALIZED` で `MOCKFS` を有効化しビルド修正、LP64 / 16 KiB 非対応ショートカットを無効化 |
| `0020` | `IOPlatformExpert` 未マッチ時の `rd=md*` 未認証 RAM ディスクルート許可 |
| `0021` | `g_crypto_funcs == NULL` 時にカーネル内蔵 `ccsha256_di()` へフォールバック |
| `0022` | 起動引数 `allow_static_exec` 指定時のみ静的 `arm64` Mach-O を許可 |
| `0023` | エンタイトルメントなしの最小 AMFI スタブ登録（`bsd/kern/amfi_static.c`） |
| `0024` | kext なしでも `IOResourceMatched` キーを記録（`!BSD` 30 秒待ち解消） |
| `0025` | `VMAPPLE` 内蔵 `IOPlatformExpert` を `registerService()`（`IOSecureBSDRoot` 30 秒待ち解消） |
| `0026` | `IOMedia` kext 不在時の `IOService::publishHiddenMedia()` NULL ガード（独自修正） |
| `0027` | `IOKitInitializeTime()` の 30 秒 `IORTC` 待ちをスキップ |

### 3. PC 版・QEMU の検証
- **0.4.0 で「次の版で直す」とした 3 件を修正**:
  - 全 EL1 例外入口（`enter_el1_exception`）で `NZCV`・`UAO`・`DIT` を 0 にクリアし、`FEAT_NMI` 広告時に `PSTATE.ALLINT` を設定（`crates/aarch64-core/src/exec.rs`）。
  - `FPCR` ビット 13（`EBF`）を書き込み可能に変更（`crates/aarch64-core/src/sysreg.rs`）。
  - QEMU と比べる `PSTATE` のビットを `0xF040_03CF` から `0xF1C0_33CF` に広げ、`DIT`・`UAO`・`ALLINT`・`SSBS` も比較（`crates/esp32xnu-pc/src/main.rs`）。
- **QEMU 11.2.0 との 1 命令ごとの比較**（`-icount shift=0,sleep=on`）:
  - 結果: **`127,568,670 / 127,568,670` 命令一致**（`mask_pac=false`, `pac_masked_diffs=0`, `pacga_synced=1,115`, `fiqs=88`, `PSTATE_MASK=0xF1C0_33CF`）
  - 比較対象: `PC`, `SP`, `X0..X30`, 32-bit 命令コード, `PSTATE`（`NZCV | DIT | UAO | PAN | ALLINT | SSBS | DAIF | EL | SPSel`）
  - 未比較: `PSTATE` の `TCO`/`BTYPE`, `V0..V31`, システムレジスタ、`pacga` 上位 32 ビット（QEMU 値で同期）
- **PC 版単体実行（`VirtualTimer` 1:1）**:
  - `FlatRam` と `CompressedSparseRam`（`hot_frames=384`, 8 MiB プール = 512 ページ）の両方で `128,108,014` 命令・割り込み `89` 回・全 25 チェックポイント・最終値（`PC=0xFFFFFE0007A708D4`, `CHK=0x7661ED3BC5E0283B`）が完全一致。
  - 圧縮統計: `pk=415/512p`（`h=384`, `c=31p`, `497,165 B` = `485 KB`）、`evict=531 (z=185 fl=3 cmp=343 raw=0)`、`reload=90 (z=5 fl=0 dec=85 raw=0)`、`compact=0`、`verify_ok=85`、`cow=130`、`z=695`。
- **ユニットテスト**（`publish/` 単独コピーで実行）: `cargo test --release` → `aarch64-core` **8/8**、`vmapple-machine` **13/13** 合格（LZ4 往復・コンパクション・1 ビット反転検出 `DecompressCorrupt` 含む）。

### 4. ESP32-S3 実機 3 回連続検証（0.5.0、SD カードなし）
- パーティション（`firmware/esp32s3/partitions_xnu.csv`）: `factory` `0x10000` (1 MiB)、`xnu_img` `0x110000` (14.5 MiB、`kernel_mem.bin` = `14,860,288 B`)。
- `xnu_img` を `cache_dbus_mmu_set` で 64 KiB × 227 ページ読み取り専用マップ。読み取り専用領域への書き込みは即停止。展開時の 64-bit FNV-1a 不一致（`MemFault::DecompressCorrupt`）も即停止。

| 回 | 起動のしかた | `rst=` | 命令数 | チェックサム | 最終チェックサム | `EMU` (`insns/s`) | `WALL` (`insns/s`) | 液晶 `fnv32` |
| --- | --- | --- | ---: | --- | --- | --- | --- | --- |
| 1 | 初回起動（書き込み後） | `Some(ChipPowerOn)` | `128,108,014` | `25/25 OK` | `0x7661ED3BC5E0283B` | `661,809 ms` (`193,572`) | `663,587 ms` (`193,053`) | `0x831ec08c` |
| 2 | USB の抜き差し | `Some(ChipPowerOn)` | `128,108,014` | `25/25 OK` | `0x7661ED3BC5E0283B` | `661,810 ms` (`193,572`) | `663,587 ms` (`193,053`) | `0x63dde5d6` |
| 3 | シリアルからのリセット | `Some(CoreUsbUart)` | `128,108,014` | `25/25 OK` | `0x7661ED3BC5E0283B` | `661,810 ms` (`193,572`) | `663,587 ms` (`193,053`) | `0x8a76ae64` |

- 全 3 回共通（ログ実測）: `MEM pk=415/512p h=384 c=31p (485KB)`、`SW evict=531 (z=185 fl=3 cmp=343 raw=0) reload=90 (z=5 fl=0 dec=85 raw=0) compact=0 verify_ok=85 cow=130 z=695`、`IO r=3235 w=3241 tx=3231B cmp=0`。`fiq=89` は、液晶の画像に出ている値です（ログの最後の `fiq` は `125M` の `84`）。画面の `RO=0` は、数えた値ではなく固定の文字です。
- `fnv32` が 3 回とも違う理由: 320×240 RGB565 生ピクセル（76,800 画素、LE 153,600 B）全体の FNV-1a 32-bit ハッシュであり、シリアル転送時の画像破損検出用。1 回目と 2 回目は `EMU`（`661809ms` vs `661810ms`）、2 回目と 3 回目は `rst=`（`ChipPowerOn` vs `CoreUsbUart`）の表示が画面上で異なるため違って正常。
- 実行速度低下（0.4.0 `256,704 insns/s` → 0.5.0 `193,572 insns/s`）: LZ4 追い出しが始まる（80M 付近）前の `5M〜75M` 時点でも `198,386〜207,171 insns/s` だった。**個別の原因切り分けは未調査**（0.5.0 では `CompressedSparseRam` の LRU 管理に加え、EL0 や Stage-1 MMU 権限チェック等の変更も入っているため、LRU 管理の負荷が主因とするのは推測）。

### 5. `publish/esp32-xnu/` 単独ビルド再現性と実機合格 `.bin` の比較
`publish/esp32-xnu/` のソースだけを一時フォルダへコピーしてビルドし、実機 3 回合格品（親フォルダ `esp32mac-sdbench` / `esp32mac-xnu` でビルド）と比較した。

| 対象 | サイズ | 比較結果 |
| --- | ---: | --- |
| `init`（`init/build_init.sh`） | `33,584 B` | **完全一致**（差分 0 B、MD5 `c1ff716bafaa305e3d582555cf11086e`） |
| `kernel_mem.bin`（`pack_xnu_qemu.py`） | `14,860,288 B` | **完全一致**（差分 0 B、MD5 `fac77297571ffedfb05f72db0126fc0f`） |
| `xnu_layout.rs`（`esp32xnu-pc --emit-s3-config`） | — | **完全一致**（差分 0） |
| 統合 `.bin` `bootloader` (`0x000000..0x008000`) | `32,768 B` | **完全一致**（差分 0 B） |
| 統合 `.bin` `partition_table` (`0x008000..0x009000`) | `4,096 B` | **完全一致**（差分 0 B） |
| 統合 `.bin` `gap` (`0x009000..0x010000`) | `28,672 B` | **完全一致**（差分 0 B） |
| 統合 `.bin` `xnu_img` (`0x110000..0xf3c000`) | `14,860,288 B` | **完全一致**（差分 0 B） |
| 統合 `.bin` `app_slot` (`0x010000..0x110000`) | `220,272 B` | **差異あり**（差分 `48,958 B`、`all` 総サイズ `15,974,400 B` は一致） |

- `app_slot` が異なる理由:
  - `esp_app_desc` の `project_name`（`esp32xnu` vs `esp32mac-sdbench`）、ビルド時刻（`09:38:58` vs `02:25:21`）、`app_elf_sha256` が異なる。
  - README 手順 4 の `--remap-path-prefix` の有無により、埋め込みパス文字列を含む `.rodata` が `22,860 B`（`publish/`）vs `23,212 B`（実機ビルド）と 352 B 短くなり、以降の `.rodata` 参照番地がずれた（`.text` `154,653 B`・`.rwtext` `9,256 B`・`.data` `4,416 B`・`.bss` `45,732 B`・`.vectors` `1,024 B` はすべて同一サイズ）。
  - 統合 `.bin` の MD5: `publish/` 単独ビルド `04d09be18fffc29f8e06d794117b883d` vs 実機合格品 `b1d3ef82f901d21ff1f84883d1bc745f`。

## 推測
- 0.4.0 → 0.5.0 の速度低下は、`80M` 命令以前の区間でも低下していることから、LZ4 圧縮そのものよりも `CompressedSparseRam` の LRU 更新や MMU/EL0 判定の追加分岐が主因と考えられる（個別の計測による切り分けは未実施）。

## 分かっている違い（0.5.0 では直していない）
- EL0 から特権命令（システムレジスタの読み書き、`ERET` など）を実行しても、例外にならずそのまま動きます（`crates/aarch64-core/src/exec.rs`）。
- 例外に入る時の `PSTATE.ALLINT` を、`SCTLR_EL1` のビット 61（`NMI`）で決めています。QEMU はビット 62（`SPINTMASK`）で決めます。今回比べた実行では、`ALLINT` はすべて一致しました。

## まだ確かめていないこと
- 0.4.0 → 0.5.0 の速度低下の各変更要素ごとの寄与率（プロファイリング未実施）。
- `publish/` 単独ビルドの `esp32xnu_all.bin`（`--remap-path-prefix` 付き、`esp32xnu` パッケージ名）そのものを実機へ書き込んだ実行。
- 0.5.0 の「USB の抜き差しのみ」での 3 回連続試験（本記録は初回起動 1 回、USB の抜き差し 1 回、シリアルからのリセット 1 回）。
- `hello from haruka_apps` より先の実行（シェル・キー入力）。
- タイマー割り込みが正しい時点で起きること。
