<p align="center">
  <img src="../../rust-client/resources/branding/xrtranslate-logo.png" alt="XRTranslate" width="120" />
</p>

<h1 align="center">XRTranslate</h1>

<p align="center">
  <a href="https://github.com/NowLoadY/XRTranslate/releases/latest"><img src="https://img.shields.io/badge/%E6%9C%80%E6%96%B0%E3%83%AA%E3%83%AA%E3%83%BC%E3%82%B9%E3%82%92%E3%83%80%E3%82%A6%E3%83%B3%E3%83%AD%E3%83%BC%E3%83%89-249C69?style=for-the-badge&amp;logo=data%3Aimage%2Fsvg%2Bxml%3Bbase64%2CPHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAyNCAyNCI%2BPHBhdGggZmlsbD0ibm9uZSIgc3Ryb2tlPSJ3aGl0ZSIgc3Ryb2tlLXdpZHRoPSIyIiBzdHJva2UtbGluZWNhcD0icm91bmQiIHN0cm9rZS1saW5lam9pbj0icm91bmQiIGQ9Ik0xMiAzdjEybS01LTUgNSA1IDUtNU00IDE2djVoMTZ2LTUiLz48L3N2Zz4%3D" alt="最新リリースをダウンロード" /></a>
</p>

<p align="center">
  <a href="https://xrtranslate.nowloady.chatgpt.site"><img src="https://img.shields.io/badge/Website-0078D4?style=for-the-badge" alt="Website" /></a>
  <a href="https://github.com/NowLoadY/XRT-Avatar-Plugin"><img src="https://img.shields.io/badge/XRT--Avatar--Plugin-DB2777?style=for-the-badge&amp;logo=github&amp;logoColor=white" alt="XRT-Avatar-Plugin" /></a>
</p>

<p align="center">
  <a href="../osc-chatbox.md"><img src="https://img.shields.io/badge/VRChat-268BD2?style=flat" alt="VRChat" /></a>
  <a href="../osc-chatbox.md"><img src="https://img.shields.io/badge/ChilloutVR-8B5CF6?style=flat" alt="ChilloutVR" /></a>
  <a href="../bigwalk-chat.md"><img src="https://img.shields.io/badge/Big%20Walk-D48824?style=flat" alt="Big Walk" /></a>
  <a href="https://github.com/NowLoadY/XRT-Avatar-Plugin/blob/main/docs/adapters/overte/installation.md"><img src="https://img.shields.io/badge/Overte-129C8C?style=flat" alt="Overte" /></a>
  <a href="https://github.com/NowLoadY/XRT-Avatar-Plugin/blob/main/docs/adapters/resonite/installation.md"><img src="https://img.shields.io/badge/Resonite-E15B80?style=flat" alt="Resonite" /></a>
  <a href="https://github.com/NowLoadY/XRT-Avatar-Plugin/blob/main/docs/adapters/secondlife/installation.md"><img src="https://img.shields.io/badge/Second%20Life-6875C9?style=flat" alt="Second Life" /></a>
</p>

<p align="center">
  <strong>デスクトップ・メディア・VRChat 向けリアルタイム字幕＆音声翻訳</strong>
</p>

<p align="center">
  <a href="../../README.md">English</a> •
  <a href="README_CN.md">简体中文</a> •
  <b>日本語</b> •
  <a href="README_KO.md">한국어</a> •
  <a href="README_DE.md">Deutsch</a> •
  <a href="README_FR.md">Français</a> •
  <a href="README_ES.md">Español</a> •
  <a href="README_RU.md">Русский</a> •
  <a href="README_SV.md">Svenska</a>
</p>

<p align="center">
  <a href="#インターフェースプレビュー">インターフェースプレビュー</a> •
  <a href="#利用ガイド">利用ガイド</a> •
  <a href="#主要なファイルとパス">主要なファイルとパス</a> •
  <a href="#citation">Citation</a> •
  <a href="#貢献者--contributors">貢献者</a> •
  <a href="#謝辞">謝辞</a> •
  <a href="#ライセンス">ライセンス</a>
</p>

<p align="center">
  言語とマイクを選択するだけで、ワンクリックでリアルタイム翻訳を開始できます。
</p>

<p align="center">
  <img src="../../assets/icons/flags/cn.svg" width="22" height="22" alt="Chinese · Traditional Chinese · Cantonese · Tibetan · Uyghur" title="Chinese · Traditional Chinese · Cantonese · Tibetan · Uyghur" />&#8203;<img src="../../assets/icons/flags/gb.svg" width="22" height="22" alt="English · Welsh · Scottish Gaelic" title="English · Welsh · Scottish Gaelic" />&#8203;<img src="../../assets/icons/flags/jp.svg" width="22" height="22" alt="Japanese" title="Japanese" />&#8203;<img src="../../assets/icons/flags/kr.svg" width="22" height="22" alt="Korean" title="Korean" />&#8203;<img src="../../assets/icons/flags/fr.svg" width="22" height="22" alt="French" title="French" />&#8203;<img src="../../assets/icons/flags/de.svg" width="22" height="22" alt="German" title="German" />&#8203;<img src="../../assets/icons/flags/es.svg" width="22" height="22" alt="Spanish · Catalan · Galician · Basque" title="Spanish · Catalan · Galician · Basque" />&#8203;<img src="../../assets/icons/flags/pt.svg" width="22" height="22" alt="Portuguese" title="Portuguese" />&#8203;<img src="../../assets/icons/flags/ru.svg" width="22" height="22" alt="Russian · Tatar · Bashkir" title="Russian · Tatar · Bashkir" />&#8203;<img src="../../assets/icons/flags/it.svg" width="22" height="22" alt="Italian" title="Italian" />&#8203;<img src="../../assets/icons/flags/eg.svg" width="22" height="22" alt="Arabic" title="Arabic" />&#8203;<img src="../../assets/icons/flags/tr.svg" width="22" height="22" alt="Turkish" title="Turkish" />&#8203;<img src="../../assets/icons/flags/th.svg" width="22" height="22" alt="Thai" title="Thai" />&#8203;<img src="../../assets/icons/flags/vn.svg" width="22" height="22" alt="Vietnamese" title="Vietnamese" />&#8203;<img src="../../assets/icons/flags/id.svg" width="22" height="22" alt="Indonesian · Javanese · Sundanese" title="Indonesian · Javanese · Sundanese" />&#8203;<img src="../../assets/icons/flags/my.svg" width="22" height="22" alt="Malay" title="Malay" />&#8203;<img src="../../assets/icons/flags/ph.svg" width="22" height="22" alt="Filipino · Tagalog · Cebuano · Waray" title="Filipino · Tagalog · Cebuano · Waray" />&#8203;<img src="../../assets/icons/flags/in.svg" width="22" height="22" alt="Hindi · Gujarati · Marathi · Tamil · Telugu · Punjabi · Assamese · Odia · Kannada · Malayalam · Sanskrit" title="Hindi · Gujarati · Marathi · Tamil · Telugu · Punjabi · Assamese · Odia · Kannada · Malayalam · Sanskrit" />&#8203;<img src="../../assets/icons/flags/pl.svg" width="22" height="22" alt="Polish" title="Polish" />&#8203;<img src="../../assets/icons/flags/cz.svg" width="22" height="22" alt="Czech" title="Czech" />&#8203;<img src="../../assets/icons/flags/nl.svg" width="22" height="22" alt="Dutch" title="Dutch" />&#8203;<img src="../../assets/icons/flags/ua.svg" width="22" height="22" alt="Ukrainian" title="Ukrainian" />&#8203;<img src="../../assets/icons/flags/se.svg" width="22" height="22" alt="Swedish" title="Swedish" />&#8203;<img src="../../assets/icons/flags/no.svg" width="22" height="22" alt="Norwegian · Norwegian Nynorsk" title="Norwegian · Norwegian Nynorsk" />&#8203;<img src="../../assets/icons/flags/dk.svg" width="22" height="22" alt="Danish" title="Danish" />&#8203;<img src="../../assets/icons/flags/fi.svg" width="22" height="22" alt="Finnish" title="Finnish" />&#8203;<img src="../../assets/icons/flags/gr.svg" width="22" height="22" alt="Greek" title="Greek" />&#8203;<img src="../../assets/icons/flags/ro.svg" width="22" height="22" alt="Romanian" title="Romanian" />&#8203;<img src="../../assets/icons/flags/hu.svg" width="22" height="22" alt="Hungarian" title="Hungarian" />&#8203;<img src="../../assets/icons/flags/bg.svg" width="22" height="22" alt="Bulgarian" title="Bulgarian" />&#8203;<img src="../../assets/icons/flags/hr.svg" width="22" height="22" alt="Croatian" title="Croatian" />&#8203;<img src="../../assets/icons/flags/sk.svg" width="22" height="22" alt="Slovak" title="Slovak" />&#8203;<img src="../../assets/icons/flags/si.svg" width="22" height="22" alt="Slovenian" title="Slovenian" />&#8203;<img src="../../assets/icons/flags/rs.svg" width="22" height="22" alt="Serbian" title="Serbian" />&#8203;<img src="../../assets/icons/flags/mk.svg" width="22" height="22" alt="Macedonian" title="Macedonian" />&#8203;<img src="../../assets/icons/flags/al.svg" width="22" height="22" alt="Albanian" title="Albanian" />&#8203;<img src="../../assets/icons/flags/by.svg" width="22" height="22" alt="Belarusian" title="Belarusian" />&#8203;<img src="../../assets/icons/flags/lt.svg" width="22" height="22" alt="Lithuanian" title="Lithuanian" />&#8203;<img src="../../assets/icons/flags/lv.svg" width="22" height="22" alt="Latvian" title="Latvian" />&#8203;<img src="../../assets/icons/flags/ee.svg" width="22" height="22" alt="Estonian" title="Estonian" />&#8203;<img src="../../assets/icons/flags/is.svg" width="22" height="22" alt="Icelandic" title="Icelandic" />&#8203;<img src="../../assets/icons/flags/ie.svg" width="22" height="22" alt="Irish" title="Irish" />&#8203;<img src="../../assets/icons/flags/lu.svg" width="22" height="22" alt="Luxembourgish" title="Luxembourgish" />&#8203;<img src="../../assets/icons/flags/mt.svg" width="22" height="22" alt="Maltese" title="Maltese" />&#8203;<img src="../../assets/icons/flags/za.svg" width="22" height="22" alt="Afrikaans" title="Afrikaans" />&#8203;<img src="../../assets/icons/flags/il.svg" width="22" height="22" alt="Hebrew · Yiddish" title="Hebrew · Yiddish" />&#8203;<img src="../../assets/icons/flags/ir.svg" width="22" height="22" alt="Persian" title="Persian" />&#8203;<img src="../../assets/icons/flags/pk.svg" width="22" height="22" alt="Urdu · Sindhi" title="Urdu · Sindhi" />&#8203;<img src="../../assets/icons/flags/bd.svg" width="22" height="22" alt="Bengali" title="Bengali" />&#8203;<img src="../../assets/icons/flags/kz.svg" width="22" height="22" alt="Kazakh" title="Kazakh" />&#8203;<img src="../../assets/icons/flags/mn.svg" width="22" height="22" alt="Mongolian" title="Mongolian" />&#8203;<img src="../../assets/icons/flags/kh.svg" width="22" height="22" alt="Khmer" title="Khmer" />&#8203;<img src="../../assets/icons/flags/mm.svg" width="22" height="22" alt="Burmese" title="Burmese" />&#8203;<img src="../../assets/icons/flags/la.svg" width="22" height="22" alt="Lao" title="Lao" />&#8203;<img src="../../assets/icons/flags/np.svg" width="22" height="22" alt="Nepali" title="Nepali" />&#8203;<img src="../../assets/icons/flags/lk.svg" width="22" height="22" alt="Sinhala" title="Sinhala" />&#8203;<img src="../../assets/icons/flags/am.svg" width="22" height="22" alt="Armenian" title="Armenian" />&#8203;<img src="../../assets/icons/flags/ge.svg" width="22" height="22" alt="Georgian" title="Georgian" />&#8203;<img src="../../assets/icons/flags/az.svg" width="22" height="22" alt="Azerbaijani" title="Azerbaijani" />&#8203;<img src="../../assets/icons/flags/uz.svg" width="22" height="22" alt="Uzbek" title="Uzbek" />&#8203;<img src="../../assets/icons/flags/kg.svg" width="22" height="22" alt="Kyrgyz" title="Kyrgyz" />&#8203;<img src="../../assets/icons/flags/tm.svg" width="22" height="22" alt="Turkmen" title="Turkmen" />&#8203;<img src="../../assets/icons/flags/tj.svg" width="22" height="22" alt="Tajik" title="Tajik" />&#8203;<img src="../../assets/icons/flags/iq.svg" width="22" height="22" alt="Kurdish · Central Kurdish" title="Kurdish · Central Kurdish" />&#8203;<img src="../../assets/icons/flags/af.svg" width="22" height="22" alt="Pashto" title="Pashto" />&#8203;<img src="../../assets/icons/flags/tz.svg" width="22" height="22" alt="Swahili" title="Swahili" />&#8203;<img src="../../assets/icons/flags/et.svg" width="22" height="22" alt="Amharic" title="Amharic" />&#8203;<img src="../../assets/icons/flags/so.svg" width="22" height="22" alt="Somali" title="Somali" />&#8203;<img src="../../assets/icons/flags/mg.svg" width="22" height="22" alt="Malagasy" title="Malagasy" />&#8203;<img src="../../assets/icons/flags/ht.svg" width="22" height="22" alt="Haitian Creole" title="Haitian Creole" />&#8203;<img src="../../assets/icons/flags/globe.svg" width="22" height="22" alt="Esperanto" title="Esperanto" />
</p>

---

## インターフェースプレビュー

初回起動時には、ウェルカムページが必要なセットアップを案内します。設定完了後もサイドバーからいつでも再度開くことができます。

<p align="center">
  <img src="../../assets/preview-Welcome-1.png" alt="XRTranslate ウェルカムページ" width="760" />
</p>

動画字幕の生成および高いパフォーマンスでの直接再生に対応しています。

<p align="center">
  <img src="../../assets/preview-GenerateVideoSubtitle.png" alt="XRTranslate 動画字幕生成" width="760" />
</p>

<p align="center">
  <img src="../../assets/preview-Translation.png" alt="XRTranslate 翻訳画面" width="900" />
</p>

OSC 字幕は、メッセージを個別に表示することも、結合して並べることも可能です。

<table>
  <tr>
    <td width="50%" align="center"><img src="../../assets/preview-OSC-Bilingual-Separate.png" alt="OSC 字幕個別表示" /></td>
    <td width="50%" align="center"><img src="../../assets/preview-OSC-Bilingual-Merge.png" alt="OSC 字幕結合表示" /></td>
  </tr>
  <tr>
    <td align="center"><sub>個別表示</sub></td>
    <td align="center"><sub>結合表示</sub></td>
  </tr>
</table>

OSC を介した高速タイピング入力とリアルタイム翻訳送信に対応しています。

<p align="center">
  <img src="../../assets/preview-OSC-type.png" alt="OSC タイピング入力とリアルタイム翻訳" width="760" />
</p>

翻訳に自分らしいスタイルを加えられます。

<p align="center">
  <img src="../../assets/preview-PromptStudio.png" alt="翻訳スタイルをカスタマイズ" width="760" />
</p>

Audio Studio なら、マイク・システム音声・翻訳ルートをすっきり確認できます。

<p align="center">
  <img src="../../assets/preview-AudioStudio.png" alt="XRTranslate Audio Studio" width="900" />
</p>

---

## 利用ガイド

[GitHub Releases](https://github.com/NowLoadY/XRTranslate/releases) から最新の Windows 版をダウンロードし、解凍して XRTranslate を起動してください。初回起動ウィザードがランタイム環境とモデルを自動的に準備します。セットアップ完了後、すぐに翻訳を開始できます。

---

## 主要なファイルとパス

| 項目 | デフォルトパス | 説明 |
| :--- | :--- | :--- |
| **モデルファイル** | `models/` | 音声認識モデルや翻訳モデルなどのモデルパッケージを格納 |
| **専門用語コーパス** | [XR Corpus](https://github.com/NowLoadY/XR-Corpus) | `runtime/xr-corpus.sqlite` に保存される編集可能な SQLite 用語グラフ |
| **実行ログ** | `runtime/logs/` | バックエンドサービスおよびクライアントの実行ログ |
| **ローカル設定** | `config.json` | ポート番号、モデル設定、レンダリングパラメータ |

### デフォルトモデルのリソース使用量

以下はデフォルト設定で、両方のモデルを GPU で実行した場合の参考値です。GPU の種類、llama.cpp のバージョン、各種設定により若干変動する場合があります。

| モデル | 用途 | ファイルサイズ | 推定 VRAM 使用量 |
| :--- | :--- | :--- | :--- |
| **音声認識モデル** | 音声認識 | 約 1.8 GB | 約 2.7 GB |
| **翻訳モデル** | 翻訳 | 約 1.1 GB | 約 1.4 GB |

両モデルを同時に実行する場合、約 **4.1 GB** の VRAM を使用します。OS や他のアプリケーション用の領域を確保するため、8 GB 以上の VRAM を搭載した GPU を推奨します。

---

## Citation

```bibtex
@misc{zhao2026xtranslatorrealtimemultilingualspeakeraware,
      title={X-Translator: A Real-Time Multilingual Speaker-Aware Speech-to-Speech Translation System},
      author={Yuxiang Zhao and Yichi Zhang and Yanjie An and Yanqiao Zhu and Zhanxun Liu and Yushen Chen and Qixi Zheng and Haina Zhu and Yunchong Xiao and Keqi Deng and Shuai Fan and Kai Yu and Xie Chen},
      year={2026},
      eprint={2607.17544},
      archivePrefix={arXiv},
      primaryClass={eess.AS},
      url={https://arxiv.org/abs/2607.17544},
}
```

---

## 貢献者 / Contributors

XRTranslate の開発へのコード貢献およびベータテストにご参加いただいた皆様に深く感謝いたします。完全な貢献者一覧、ソーシャルリンク、および貢献内容については [docs/contributors.md](../contributors.md) をご覧ください。

---

## 謝辞

オリジナルの [X-Translator](https://github.com/zhaoyx239/X-Translator) プロジェクトおよびその開発者チームの卓越した貢献に心より感謝申し上げます。

また、[XTalk](https://github.com/xcc-zach/xtalk)、[X-ASR](https://github.com/Gilgamesh-J/X-ASR)、[Paraformer](https://github.com/modelscope/FunASR)、[SenseVoice](https://github.com/FunAudioLLM/SenseVoice)、[NiuTrans LMT](https://github.com/NiuTrans/LMT)、[Hunyuan-MT](https://github.com/Tencent-Hunyuan/Hunyuan-MT)、[X-Voice](https://github.com/sunnyxrxrx/X-Voice)、[IndexTTS](https://github.com/index-tts/index-tts)、[OpenSTBench](https://github.com/sjtuayj/OpenSTBench) に感謝いたします。

インスピレーションと多大な貢献をいただいた [Yakutan](https://github.com/febilly/Yakutan) および作者の [febilly](https://github.com/febilly) 氏に深く感謝いたします。

## ライセンス

本リポジトリには、異なるオープンソースライセンスの下で公開されているコードが含まれています：

- オリジナルプロジェクト X-Translator に由来するコードは [MIT License](../../LICENSE-MIT) を継承します。
- Rust ネイティブクライアントおよび新規追加コードは [GNU Affero General Public License v3.0 (AGPL-3.0)](../../LICENSE) の下で提供されます。

詳細なライセンス範囲については、リポジトリ内のライセンスファイルおよび対応するソースコードをご参照ください。
