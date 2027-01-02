# Animated2D Desktop Viewer

ゲームから抽出した 2D キャラクターアセットを、**元ゲームのランタイムに依存せず**再生する
デスクトップビューア／ランタイムです。目的はひとつ、**デスクトップでキャラクターを正しく
再生すること**です。

対象のソースエコシステム:

- **Live2D Cubism**（Cubism 3 以降。Cubism 2 は未対応）
- **Spine**（複数の歴史的バージョン）
- 上記を Unity の AssetBundle に同梱した変種

インポータは対象タイトル名ではなく、復元するアセットの形で命名しています。

| インポータ | 入力 |
| --- | --- |
| `unity_cubism` | Unity AssetBundle に同梱された Cubism モデル |
| `spine_bytes` | `.skel.bytes` / `.atlas.txt` / `.png` で配布される Spine スケルトン |
| `unity_spine` | Unity AssetBundle に同梱された Spine リグ（立ち絵・idle のみ） |
| `cubism_files` | `.model3.json` と `.moc3` / テクスチャ / モーション / 物理 / ポーズのファイル群（フォルダ） |
| `generic` | 素の Spine JSON / バイナリ / atlas |

---

## 現在の状態

Spine と Cubism の両方をインポートし、同じ透過デスクトップビューアで再生できます。

- **Spine:** 3.8 / 4.0 / 4.1 / 4.2 の公式サンプル 86 組（`.skel` と `.json`）を読み込み、どちらからも
  同じ動きになることを確認しています（頂点位置の差はリグの座標で最大 5.6 で、JSON の数値が丸められて
  いるためです）。3.8 は Unity に同梱された実物のリグでも検証済みです。IK / transform / path /
  物理演算（4.2）の各コンストレイント、
  deform、描画順、クリッピング、ミキシング、bounding box によるヒット判定を実装しています。
  4.1 以降の連番画像（シーケンス）も再生し、スキンに属するボーンとコンストレイントはそのスキンを選んだときだけ
  動かします（どちらも、以前にインポートしたパッケージは再インポートが必要です）。
  複数の実物のリグの idle をビューアで再生し、目視で確認しています。
- **Cubism:** MOC3 を独自に解析し（Cubism Core は使いません）、AnimationClip から復元した
  モーション、物理演算、視線追従リグ、アニメーションする描画順、グルー、デフォーマの
  不透明度、モーションによるパーツの表示切り替えを再生し、ヒット領域を判定します。エモーションは元の AnimatorController の
  遷移どおり 1 回再生して既定モーションへ戻ります。実在する 3 体のモデル（各フル版と軽量版）で確認しています。
  ブレンドシェイプ（MOC3 の 4 / 5）とキーフォームの乗算色・スクリーン色にも対応しています。
  こちらは実在する 271 体（うち 96 体が 4 または 5）を読み込んで確認しただけで、公式ランタイムとは
  比較していません。古い変換方式（SDK 3.3 より前）のワープデフォーマも再現します（公式ランタイムとは未比較）。
  `.model3.json` のフォルダに待機モーション（`idle`）と `effect` という名前のモーションがあれば、後者を背景の演出（雲、泡、照明など）とみなし、
  ほかのモーションの下で常に再生します（ファイルには書かれていないため推定です）。
  目を開けたままの待機モーション（2 秒以上）には、`EyeBlink` グループのパラメータを使って約 4 秒ごとのまばたきを加えます
  （間隔と速さは、実在する 257 体の待機モーションの中央値です）。

**未検証の点:**

- Spine の transform / path / 物理コンストレイントは、プロパティテストと手計算の数値で
  固めたもので、公式ランタイムとの比較はしていません。物理は公式サンプル 4 体で目視確認しています。
- Cubism の評価規則は手計算のテストと実モデルでの確認で固めたもので、公式ランタイムとの
  比較はしていません。ヒット判定も SDK の判定とは比較していません。根拠と未確定事項は
  [`docs/cubism-moc3.md`](docs/cubism-moc3.md) に記録しています。

**既知の未対応:**

- Spine: 3.8 より前のバイナリ、4.3 以降、4.2 のベータ版（4.2.48 より前）で書き出したバイナリ。
  3.5 より前の JSON は一部のみ対応します（古い形式の重み付きメッシュと当たり判定ボックスは読み込めず、
  メッシュ変形と反転は警告を出して無視します）。
- Cubism: 表情、AssetBundle のポーズ（`.model3.json` のフォルダの `pose3.json` は反映します。
  公式ランタイムとは未比較です）、モデル単位のカーブ（不透明度。まばたきとリップシンクは
  `.model3.json` のフォルダでは反映し、AssetBundle では未対応）、作者が設定したモーションのフェード
  時間（クロスフェードはビューアの既定時間を使います。AnimatorController の遷移で既定
  モーションへ戻る場合だけは元の時間を使います。`.model3.json` のフォルダでは、終わりの
  0.5 秒以内に印（値のないイベント）を持つモーションは 1 回だけ再生し、印の時点から終わりまでかけて待機
  モーションへ戻ります。印の意味はファイルに書かれていないため推定です。印のないタッチモーションは
  待機ポーズの間を 0.25 秒でつなぎます）。

いずれも黙って捨てず、読み込み時に報告します。

---

## 設計の核

**Spine と Cubism を相互変換しません。** 双方を別々の内部 IR に正規化し、共通の
インターフェース（`AnimatedModel`）の裏に隠します。モデルはレンダラ非依存の描画
プリミティブ（`RenderMesh`）を出力し、レンダラはそれを描くだけです。

```text
Game Asset Bundle / Extracted Files
        ↓  importers/   アセットの探索と再構成のみ
Source Format Detector
        ↓  formats/     バージョン別デコード → IR
Spine Decoder | Cubism Decoder
        ↓
Normalized Animated2D Model (IR)
        ↓  runtime/     決定論的なアニメーション評価
Runtime / Animator
        ↓  renderer/    ソース形式に非依存
Renderer
        ↓  desktop/
Desktop Host
```

守る不変条件は 2 つです。

1. **ゲーム固有の知識を `importers/` より下流に漏らさない**
2. **ソースバージョン固有の知識を `formats/` より下流に漏らさない**

---

## クレート構成

Rust の cargo workspace です。レンダリングは `wgpu`、デスクトップシェルは `winit` +
`tray-icon` を使います。

| クレート | 役割 |
| --- | --- |
| `a2d-core` | IR 型、数学、`AnimatedModel`、`RenderMesh`、エラー分類、`LoadReport` |
| `a2d-spine` | atlas パーサ、内容ベースのバージョン検出、JSON（3.5〜4.2、それより前は一部のみ）とバイナリ（3.8 / 4.0〜4.2）のデコーダ |
| `a2d-cubism` | MOC3 の解析、キーフォーム補間、ワープ／回転デフォーマ、グルー、モーション、物理演算、視線追従 |
| `a2d-unity` | UnityFS コンテナ、serialized file、オブジェクト目録、MonoBehaviour 本体、AnimationClip、AnimatorController、Transform 階層の読み取り |
| `a2d-import` | `generic` / `spine_bytes` / `unity_cubism` / `unity_spine` / `cubism_files` の各インポータ |
| `a2d-pack` | `.a2dpack` の読み書き、マニフェスト、決定論的シリアライズ、`validate` |
| `a2d-runtime` | Spine のボーン変換、タイムライン、スキニング、コンストレイント、物理演算、ミキシング、idle |
| `a2d-render` | wgpu 描画、テクスチャキャッシュ、バッチング、ブレンドモード、ステンシルクリッピング、オフスクリーン描画 |
| `a2d-desktop` | 透過フレームレスウィンドウ、ドラッグ、クリックスルー、最前面、トレイ、設定の永続化 |
| `a2d-cli` | `animated2d` バイナリ |

依存は一方向です。`a2d-render` と `a2d-runtime` は `a2d-import` や `a2d-unity` に
依存できません。逆向きに必要になった型は `a2d-core` へ移します。

---

## CLI

```bash
animated2d inspect  <input>                  # 形式・バージョン・テクスチャ・アニメーション・未対応機能を表示
animated2d import   <input> -o <out.a2dpack> # 正規化済みパッケージを作る
animated2d validate <package.a2dpack>        # パッケージを検査する
animated2d preview  <input>                  # デスクトップビューアで開く（パッケージでも可）
animated2d preview                           # 最後に表示したキャラクターを開き直す
                                             # （どちらも preview は省略可。Windows では実行ファイルのダブルクリックや、ファイル・フォルダー 1 つのドロップでも開きます）
animated2d preview  <input> -o <dir>         # 0.0 / 0.25 / 0.5 / 1.0 秒を PNG に描画
```

- Windows でダブルクリックやドロップから開いたときは、キャラクターが表示されるとコンソールのウィンドウが閉じます。
  開けなかったときは、理由を読めるように Enter キーを押すまで残ります。
- `<input>` は単一のアセットでもディレクトリでも構いません。判定はファイルの内容で行い、
  拡張子には頼りません。判定が曖昧なときは推測せずエラーにします。
- `--game <name>` で使うインポータを指定できます（`generic` / `spine_bytes` /
  `unity_cubism` / `unity_spine` / `cubism_files`）。`inspect` と `import` で使え、`preview` では
  パッケージ以外の入力に効きます。
- `preview` には、パッケージのほか `import` と同じ入力（モデルのフォルダや Unity バンドル）も渡せます。
  パッケージを作らずにその場で開きます。
- `preview -o` は GPU が必要です。各フレームのドローコール数・三角形数・フレーム
  バッファのフィンガープリントを表示し、PNG を書き出します。Spine の物理演算による揺れは
  画像に反映されません（揺れのない状態で描画します）。
- `preview` の `--exit-after <秒>` は手動終了と同じ経路でビューアを閉じます。計測は
  ウィンドウが開いてから始まり、終了時に描画したフレーム数を表示します。`--hidden` は
  ウィンドウを不可視で開きます。どちらもスクリプトやテスト向けです。

### `validate`

テクスチャ欠損、未解決のアタッチメントや参照、非対応のタイムライン・コンストレイント、
不正なボーン親子やスロット参照、壊れた atlas 参照を検査します。インポート時に記録された
内容もあわせて表示します。

インポート時の記録は 2 種類に分かれます。

- **情報:** 元のランタイムとまったく同じに再生されることを確認できたもの（何も捨てず、
  近似もしていない）。表示はしますが、検査は失敗しません。
- **問題:** それ以外のすべて。データを捨てた、近似した、あるいは元と同じだと確認できて
  いないもの。1 件でもあれば終了コード 1 になります（パッケージを読み込めない場合は
  別の終了コードです）。

「情報」に分類するのは、元の挙動を検証できた場合だけです。

---

## ビューア

| 操作 | 動作 |
| --- | --- |
| ドラッグ | キャラクターを移動 |
| 中ボタンでドラッグ | キャラクターを移動（ウィンドウの端からでも移動でき、リアクションは再生しません） |
| クリック | リアクションのモーションを再生（タッチ領域を持つモデルでは、領域の外のキャラクターをクリックすると、下記の待機中のモーションをすぐに再生） |
| ウィンドウの端をドラッグ | ウィンドウのサイズを変更 |
| スクロール | 拡大縮小 |
| ファイルやフォルダをドロップ | そのキャラクターを開く（パッケージ、モデルのフォルダ、Unity バンドル。2,000 ファイルを超えるフォルダは開きません。複数なら最後の 1 つを表示します。クリックスルー中と Wayland では使えません） |
| `Space` | 一時停止／再開 |
| `Tab` | 次のアニメーション |
| `M` | 次のモデル |
| `L` | マウスカーソルを目で追う（視線追従リグを持つ Cubism モデル） |
| `T` | 最前面表示の切り替え |
| `C` | クリックスルーの切り替え |
| `F` | 左右反転 |
| `R` | 位置とサイズをリセット（拡大率とウィンドウサイズを既定値に戻し、画面の中央へ移動） |
| `Esc` | 終了 |

Windows では、ウィンドウのうちキャラクターのいない部分はマウスに反応せず、その下にあるウィンドウやデスクトップをそのまま操作できます
（サイズ変更用の端を除く。背景が透過しない場合はウィンドウ全体が反応します）。移動やスクロール、ファイルのドロップは、キャラクターの上で行ってください。

待機中のキャラクターは、操作しなくても 8〜20 秒たつごとにモーションをひとつ再生します。名前に `idle` を含むほかの
モーションか、別の待機ポーズへ移るモーションがあればそれを使います（移った先からは、次の番で元のポーズへ戻り始めます）。
どちらもなければ、既定のアニメーションで待機している間だけ、名前に単語 `main` を含むもの、それもなければクリックの
リアクションを再生して待機に戻ります。どれもないキャラクターは待機を続けます。

静止画のキャラクター（長さのないアニメーションだけを持つ Spine リグ）は、クリックや待機中のタイマーで別の表情を
3 秒間表示します。

トレイメニューからは、モデルとアニメーションとスキンの選択（Skin。スキンが 2 つ以上あるモデルのみ）、別のキャラクターを新しいウィンドウで開く
（Open in new window。複数のキャラクターを同時に表示できます）、一覧から外す
（Remove from list。表示中のキャラクター以外を選べます。ファイルは消さず、記憶した設定だけを忘れます。もう一度開けば一覧に戻ります）、一時停止、再生速度（Speed。0.25〜2 倍）、サイズ（Size。画面の高さの 20〜100%）、
位置（Position。画面の四隅と中央、次の画面 Next screen の中央。キャラクターの端を画面の端に合わせ、Windows ではタスクバーを避けます。Wayland では使えません）、最前面、クリックスルー、
カーソル追従、フレームレートの半減（Half frame rate。CPU 使用率がほぼ半分になり、動きの滑らかさは
少し落ちます）、左右反転（Mirror）、位置とサイズのリセット、終了を操作できます。クリックスルー中はウィンドウが
マウスを受け取らないため、トレイが唯一の操作手段になります。

スキンを持つキャラクター（Spine）は既定のスキンで開きますが、既定のスキンで表示される部位が最も多いスキンの半分に満たない場合は、最も多いスキン（複数あれば最初のもの）で開きます。

変更があれば 5 秒ごとに、また終了時に保存し、次回起動時に復元するもの（終了せずに Windows をシャットダウンしても残ります）:

- 最後に閉じたウィンドウの位置とサイズ、最前面・クリックスルー・カーソル追従・フレームレート半減・再生速度の設定（すべてのモデル）
- 選択中のモデルと、キャラクターごとのアニメーション、スキン、拡大率、位置、左右反転、ウィンドウの
  位置とサイズ（パッケージのほか、直接開いたモデルのフォルダと Unity バンドルも記憶します。`--game` を付けて開いたものと、2,000 ファイルを超えるフォルダは記憶しません）

ビューアは、開くキャラクターを表示したまま最後に閉じた場所に開きます。まだ場所の記録がない
キャラクターは、最後に閉じたウィンドウの場所に開きます。その場所が接続中のどの画面にもないときは、
OS が決めた場所に開きます。Windows では、別のビューアと大きく重なるときは横にずらします（記録した
場所に開くときは、まったく同じ場所に別のビューアがあるときだけ）。ビューアの中でモデルを切り替えても、
ウィンドウは動きません。

ビューアを同時に複数開いた場合、各ビューアは自分が変更した設定だけを書き込みます。
次回に開くモデルは、原則として最後に閉じた（閉じずに終わったときは最後に設定を保存した）ビューアのものです。
最小化している間、場所は記録しません。

グラフィックスドライバの更新や異常終了、ビデオメモリの不足で描画デバイスが失われたときは、同じウィンドウの
まま新しいデバイスを取り直し、選択中のアニメーションを最初から再生します。取り直せないうちは、間隔を空けながら
試し続けます。5 分たっても戻らなければソフトウェア描画に切り替え（動作は遅くなります）、それもできなければ
エラーを表示して終了します。

ビデオメモリが足りなくなると、以後テクスチャを 1 辺 2048 ピクセルまで（まだ足りなければ 1024 ピクセルまで）に
縮小して使います。Windows の Direct3D 12 では、描画デバイスが失われる前に縮小を試みます。キャラクターを大きく
表示すると、少しぼやけることがあります。ビューアを開き直すと元の大きさに戻ります。

保存先は、Windows では `%APPDATA%\animated2d\config.json`、
macOS では `~/Library/Application Support/animated2d/config.json`、それ以外では
`$XDG_CONFIG_HOME/animated2d/config.json` です。環境変数 `A2D_CONFIG_DIR` で上書き
できます。

Windows では透過ウィンドウを DirectComposition 経由で描画します。表示には `--release`
ビルドを推奨します（デバッグビルドでは CPU 側の評価が遅くなります）。

---

## 内部パッケージ形式 `.a2dpack`

ビューアは生のゲームアセットを読まず、必ず正規化済みパッケージを読みます（モデルのフォルダや
Unity バンドルを直接開いたときは、CLI がメモリ上で同じパッケージに変換してから渡します）。

```text
character.a2dpack/
├─ manifest.json
├─ model.bin        # 正規化済み IR（ゲーム側のオブジェクトグラフではない）
├─ textures/
├─ animations/
└─ metadata/
```

```json
{
  "formatVersion": 25,
  "modelType": "spine",
  "sourceGame": "spine_bytes",
  "sourceFormat": "spine-3.8",
  "displayName": "CharacterName",
  "defaultAnimation": "idle",
  "textures": [],
  "animations": []
}
```

シリアライズは決定論的です（フィールド順は固定、マップはソート、浮動小数の書式も固定）。
レイアウトを変えるたびに `formatVersion` を上げ、ローダは古い版も読みます。
形式 10 から、回転タイムラインのキーは最短弧で補間できる形に展開して保存します。それ以前のパッケージで回転キーの差が 180 度を超えるものは、`validate` が「ボーンが遠回りに回る場合があるので再インポートしてください」と通知します。
インポート時の記録は、問題が `importWarnings`、情報が `importNotes` に入ります（空なら
省略。`validate` を参照）。

---

## ビルドと開発

```bash
cargo build --workspace
cargo test  --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
```

CI はプルリクエストと `main` への push ごとに、Linux で fmt・clippy・テスト、Windows で
clippy・テスト、macOS で描画テストとビューアの起動テストを実行します。主なターゲットは **Windows** です。

### リリース

| プラットフォーム | ダウンロード |
| --- | --- |
| Windows (x86_64) | [`animated2d-x86_64-pc-windows-msvc.zip`](https://github.com/Ign1s-Reiga/animated2d-previewer/releases/latest/download/animated2d-x86_64-pc-windows-msvc.zip) |
| Linux (x86_64) | [`animated2d-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/Ign1s-Reiga/animated2d-previewer/releases/latest/download/animated2d-x86_64-unknown-linux-gnu.tar.gz) |
| macOS (Apple silicon) | [`animated2d-aarch64-apple-darwin.tar.gz`](https://github.com/Ign1s-Reiga/animated2d-previewer/releases/latest/download/animated2d-aarch64-apple-darwin.tar.gz) |

変更点と注意は[最新のリリース](https://github.com/Ign1s-Reiga/animated2d-previewer/releases/latest)にあります。署名がないこと、チェックサムの
確認方法、Linux で必要なパッケージは、次のナイトリービルドと同じです。

### ナイトリービルド

`main` にコミットがあった日に毎晩ビルドしたバイナリを、`nightly` プレリリースとして公開して
います。同じタグに上書きされるため、以下のリンクは常に最新版を指します。

| プラットフォーム | ダウンロード |
| --- | --- |
| Windows (x86_64) | [`animated2d-x86_64-pc-windows-msvc.zip`](https://github.com/Ign1s-Reiga/animated2d-previewer/releases/download/nightly/animated2d-x86_64-pc-windows-msvc.zip) |
| Linux (x86_64) | [`animated2d-x86_64-unknown-linux-gnu.tar.gz`](https://github.com/Ign1s-Reiga/animated2d-previewer/releases/download/nightly/animated2d-x86_64-unknown-linux-gnu.tar.gz) |
| macOS (Apple silicon) | [`animated2d-aarch64-apple-darwin.tar.gz`](https://github.com/Ign1s-Reiga/animated2d-previewer/releases/download/nightly/animated2d-aarch64-apple-darwin.tar.gz) |

一覧とリリースノートは [Releases](https://github.com/Ign1s-Reiga/animated2d-previewer/releases/tag/nightly)、
ビルドログは [Actions](https://github.com/Ign1s-Reiga/animated2d-previewer/actions/workflows/nightly.yml)
にあります。チェックサムは同じリリースの `SHA256SUMS` で検証できます。

```bash
sha256sum -c SHA256SUMS --ignore-missing
```

Linux では GTK 3、libxdo、libxkbcommon-x11 が必要です。トレイアイコンには
libayatana-appindicator3 も使います（なくてもビューアは開きますが、トレイは出ません）。
ナイトリーの動作には Ubuntu 24.04 以降（glibc 2.39 以降）が必要で、次のように入れます。

```bash
sudo apt install libgtk-3-0t64 libxdo3 libxkbcommon-x11-0 libayatana-appindicator3-1
```

- **プレリリースです。** 上のリリースとは違い、`main` の状態をそのまま反映します。
- **署名していません。** Windows SmartScreen と macOS Gatekeeper が警告を出します。
  macOS では実行前に `xattr -d com.apple.quarantine animated2d` が必要です。
- **公開前にフォーマット・lint・テストを通します。** ビューアの起動は公開前には確認しません。変更のたびに CI が、描画テストとともに Windows、macOS、Linux（仮想画面）で確認しています。
  ナイトリーが緑でも、お使いの環境で正しく表示されることまでは保証しません。

---

## テスト

| 種別 | 内容 |
| --- | --- |
| ユニット | バイナリパーサ、バージョン検出、ボーン変換、スキニング、補間、ベジェ、描画順、クリッピング、atlas、命名の正規化 |
| ゴールデン | `ソースアセット → インポータ → IR → 決定論的シリアライズ` をコミット済みフィクスチャと比較 |
| ビジュアル回帰 | `0.0s / 0.25s / 0.5s / 1.0s` で描画し、決定論性・時間による変化・描画範囲を検査（Spine・Cubism とも）。基準画像はコミットせず、`A2D_BASELINE_DIR` を設定したときだけ許容誤差付きで比較 |
| 実アセット | `#[ignore]` 付きで、環境変数で指定したローカルの実アセットに対して実行（[`tests/README.md`](tests/README.md)） |

抽出したゲームアセットと proprietary SDK バイナリはコミットしません。実アセットは
gitignore された `tests/fixtures/local/` などローカルに置き、リポジトリには合成または
手書きの最小モデルと IR スナップショットだけを置きます。

---

## やらないこと

- Spine Editor / Cubism Editor との互換
- モデルの編集・オーサリング
- proprietary なプロジェクト形式への書き戻し
- 戦闘固有の挙動、ゲームサーバのエミュレーション
- Spine と Cubism の相互変換
- 3D レンダリング

---

## 設計上の決定

- **Cubism Core は使いません。** MOC3 は `a2d-cubism` が独自に解析します。プロジェクトを
  再配布可能に保ち、proprietary バイナリに依存しないためです。
- **Unity の読み取りは自前実装です。** `a2d-unity` が UnityFS と serialized file を
  直接読みます。外部依存は LZ4 の展開（`lz4_flex`）だけです。
- **デスクトップシェルは `winit` + `wgpu` + `tray-icon` です。**

技術資料:
[`docs/requirements.md`](docs/requirements.md)（仕様）、
[`docs/cubism-moc3.md`](docs/cubism-moc3.md)、
[`docs/cubism-physics.md`](docs/cubism-physics.md)、
[`docs/unity-animator-controller.md`](docs/unity-animator-controller.md)。

---

## ライセンス

本リポジトリの**ソースコード**は、以下のいずれかのライセンスの下で提供されます。
利用者はどちらかを選択できます。

- Apache License, Version 2.0
  ([LICENSE-APACHE](LICENSE-APACHE) または <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT License
  ([LICENSE-MIT](LICENSE-MIT) または <http://opensource.org/licenses/MIT>)

Rust エコシステムの慣例に従ったデュアルライセンスです。各クレートの `Cargo.toml` にも
`license = "MIT OR Apache-2.0"` として記載しています（`publish = false` のため
crates.io へは公開されません）。トップレベルの [LICENSE](LICENSE) は両者への案内であり、
実際の条文は上記 2 ファイルです。

このライセンスが適用されるのは本リポジトリのコードのみです。ゲームアセットおよび
proprietary SDK バイナリはリポジトリに含まれておらず、それらの権利は各権利者に帰属します。

### コントリビューション

明示的に別段の定めをしない限り、Apache-2.0 ライセンス第 5 条の定義に従い、
本プロジェクトへ意図的に提出されたコントリビューションは上記のデュアルライセンスの下で
ライセンスされ、追加の条件は付されません。

---

## 免責

本プロジェクトは、**学術的用途および個人的用途**を想定して提供されます。

- **学術的用途** — 非公開フォーマットの解析と、その記録。
- **個人的用途** — 利用者自身が所有するソフトウェアから自分で抽出したアセットを、
  個人的にオフラインで閲覧すること。

DRM の回避、ライセンスチェックの迂回、ゲームサーバとの通信、アカウント操作の
自動化は実装しません。ゲームアセットおよび proprietary SDK バイナリの再配布も
行いません。抽出したアセットの第三者への配布も想定していません。

アセットの取得・保持・利用が各権利者の利用規約および適用法に適合するかどうかの
判断と責任は、利用者に帰属します。

なお、ここに書いたのは**本ツールの想定用途**であり、ソースコードのライセンス条件では
ありません。コードそのものは上記のとおり MIT / Apache-2.0 のデュアルライセンスで、
その許諾範囲は本節によって狭められるものではありません。
