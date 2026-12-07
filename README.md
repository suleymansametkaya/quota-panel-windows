# Yapay Zekâ Limitleri (Windows) · AI Quota Limits (Windows)

## License

This project is licensed under the MIT License. See [LICENSE](LICENSE).

Windows 10/11 sistem tepsisinde Codex, Claude Code ve Antigravity kullanım limitlerini sıfır bağımlılıkla ve çok düşük kaynak tüketimiyle izleyen yerel (native) Rust uygulaması.

A lightweight, zero-dependency native Rust Windows 10/11 system tray monitor for Codex, Claude Code, and Antigravity usage limits.

[Türkçe](#turkce) · [English](#english) · [KDE Plasma 6 / Linux](https://github.com/suleymansametkaya/quota-panel)

<a id="turkce"></a>
## Türkçe

<p align="center"><img src="docs/images/quota-panel-windows.png" alt="Yapay Zekâ Limitleri Windows açılır penceresi" width="320"></p>

*Windows 11 saydam Acrylic açılır penceresinden bir ekran görüntüsü. Gösterilen limitler ve yenilenme zamanları oturuma göre değişir.*

### Amaç ve mimari

- **Tam yerel (native) Rust:** Win32 + Direct2D + DirectWrite ile yazılmıştır; Electron, WebView2 veya Python çalışma zamanı gerektirmez.
- **Çok düşük kaynak tüketimi:** Tek taşınabilir `~465 KB` `.exe` dosyasıdır. Başlangıçta (`--startup`) Direct2D/DirectWrite DLL'lerini bile yüklemeden önbellekten anında açılır (~1.6 MB private bellek, ~9 MB çalışma kümesi); kullanıcı 10 dakikadan uzun süre boştayken arka plan sorgularını otomatik durdurur.
- **Windows 11 uyumlu sade tasarım:** Arka plana uyum sağlayan yerel Windows 11 Acrylic buzlu cam yüzeyi, koyu/açık tema otomatik algılama, yüksek DPI desteği ve konsol penceresi açmadan (`CREATE_NEW_CONSOLE` + `SW_HIDE` + Job Object) sessiz arka plan sorgusu.

### Görev çubuğu halkası

<p align="center"><img src="docs/images/ring-states.svg" alt="Yeşil, sarı, kırmızı ve verisiz tepsi halkası örnekleri" width="360"></p>

Sistem tepsisindeki dinamik halka, ayarlarda seçilen servisin ilk limit penceresinde **kalan kullanım oranını** gösterir. Varsayılan uyarı eşiği %30'dur:

| Renk | Varsayılan kalan kullanım | Anlamı |
| --- | --- | --- |
| Yeşil | %51–100 | Yeterli kullanım hakkı var. |
| Sarı | %31–50 | Kullanım hakkı azalıyor. |
| Kırmızı | %0–30 | Uyarı eşiğine ulaşıldı. |
| Gri | Veri yok | Seçilen servis için limit verisi alınamadı. |

Uyarı eşiğini ayarlardan değiştirebilirsiniz. Sarı aralık, seçilen eşikten sonraki 20 yüzde puanını kapsar; daha yüksek değerler yeşildir.

### Özellikler

- **Canlı kota görünümü:** Codex, Claude Code ve Antigravity için 5 saatlik ve haftalık pencereleri, kalan yüzdeleri, yenilenme tarih/saatini ve canlı geri sayımı gösterir. Mevcutsa Codex yenileme hakları da görünür.
- **Anlık önbellek izleyici:** `%LOCALAPPDATA%\quota-panel\` klasörünü Windows `ReadDirectoryChangesW` olayıyla sıfır CPU yüküyle izler; Claude veya Antigravity durum satırından yeni veri düştüğü anda arayüzü günceller.
- **Spam korumalı düşük-kota bildirimleri:** Bir pencere uyarı eşiğinin altına düştüğünde reset döngüsü başına en fazla bir kez Windows tepsi bildirimi gösterir (Ayarlar'dan açılıp kapatılabilir).
- **Tanı ekranı:** Sağ tık menüsünden veya Ayarlar altından hangi CLI'ların bulunduğunu, son sorgu gecikmesini (ms), hata ayrıntılarını ve anlık RAM kullanımını görebilirsiniz.
- **Çift dil ve başlangıç entegrasyonu:** Türkçe (varsayılan) ve İngilizce arasında anlık geçiş; tek tıkla **Windows ile başlat** (`HKCU\...\Run` üzerinden `--startup` ile düşük başlangıç etkisi).

### Gereksinimler ve kurulum

- **İşletim sistemi:** Windows 10 veya Windows 11 (64-bit; saydam Acrylic görünümü Windows 11 22H2+ ile tam desteklenir).
- **Derleme için:** [Rust toolchain](https://rustup.rs/) (`rustc` ve `cargo`, MSVC hedefi).
- İzlemek istediğiniz servislerin resmî CLI uygulamalarını ayrıca kurup kendi hesaplarınızla oturum açmalısınız.

Depoyu klonlayıp derlemek için:

```powershell
git clone https://github.com/suleymansametkaya/quota-panel-windows.git
cd quota-panel-windows
cargo build --release
```

Üretilen tek taşınabilir ikili dosya `target\release\quota-panel.exe` konumundadır. Doğrudan çalıştırabilir, sağ tık menüsünden veya Ayarlar'dan **Windows ile başlat** seçeneğini açabilirsiniz.

#### Yardımcı CLI alt komutları

```powershell
quota-panel.exe --show          # Paneli doğrudan açık başlatır
quota-panel.exe --startup       # Başlangıç modu (önbellekten anında açılış, 60 sn gecikmeli ilk sorgu)
quota-panel.exe probe           # Tüm etkin sağlayıcıları sorgulayıp JSON çıktısı verir
quota-panel.exe setup-claude    # Claude Code statusLine bağlantısını kurar
quota-panel.exe setup-agy       # Antigravity CLI statusLine bağlantısını kurar
```

### Servisleri bağlama

| Servis | Bağlantı |
| --- | --- |
| **Codex** | Codex CLI ile oturum açın. Uygulama `codex.exe`'yi (`CODEX_BIN`, `PATH`, `%LOCALAPPDATA%\Programs\OpenAI\Codex\bin\codex.exe`, `npm` veya Appx üzerinden) otomatik bulur ve yerel `app-server` üzerinden limitleri okur. |
| **Claude Code** | Ayarlar'dan **Claude Bağla** düğmesine basın (veya `quota-panel.exe setup-claude`). Mevcut bir özel durum satırı varsa üzerine yazmaz; ilk API yanıtından sonra yerel önbellek otomatik güncellenir. |
| **Antigravity CLI** | `agy.exe` ile oturum açın (`AGY_BIN`, `PATH` veya `%USERPROFILE%\.gemini\bin\agy.exe`). Uygulama salt okunur `agy usage --output-format json` JSON yanıtını en fazla dakikada bir okur; isteğe bağlı olarak **Antigravity Bağla** (`setup-agy`) ile durum satırı aktarımı da kurulabilir. |

### Gizlilik ve güvenlik

- Tüm kota verileri yalnızca bu bilgisayardaki yerel oturumlardan okunur; hesap anahtarları, token'lar veya `accountId` gibi kimlik bilgileri önbelleğe yazılmaz ve arayüze aktarılmaz.
- Tüm JSON okuma ve akış girdileri **1 MiB boyut** ve **64 katman derinlik** sınırı ile doğrulanır; yerel ayarlar ve önbellekler `%LOCALAPPDATA%\quota-panel\` altında atomik (`MoveFileExW`) olarak saklanır.

---

<a id="english"></a>
## English

<p align="center"><img src="docs/images/quota-panel-windows-en.png" alt="English visual translation of the Windows AI Quota Limits flyout" width="320"></p>

*English visual translation of the Windows 11 Acrylic flyout. Switch between Turkish and English in Settings; quota values and reset times vary by session.*

### Purpose & architecture

- **Pure native Rust:** Built directly on Win32, Direct2D, and DirectWrite — no Electron, no WebView2, and no Python runtime.
- **Minimal resource footprint:** Single portable `~465 KB` `.exe`. In startup mode (`--startup`), it renders the tray ring immediately from local cache without even loading `d2d1.dll`/`dwrite.dll` (~1.6 MB private memory, ~9 MB working set) and automatically pauses background polling when the user is idle for more than 10 minutes.
- **Native Windows 11 feel:** Adaptive Windows 11 translucent Acrylic backdrop, automatic dark/light theme detection, per-monitor high-DPI support, and silent child execution (`CREATE_NEW_CONSOLE` + `SW_HIDE` + Job Object cleanup) with zero console flashes.

### System tray ring

<p align="center"><img src="docs/images/ring-states.svg" alt="Examples of green, yellow, red, and unavailable tray rings" width="360"></p>

The dynamic ring in the system tray shows the **remaining quota** in the first limit window of the service selected in Settings. The default warning threshold is 30%:

| Color | Default remaining quota | Meaning |
| --- | --- | --- |
| Green | 51–100% | Plenty of quota remains. |
| Yellow | 31–50% | Quota is getting low. |
| Red | 0–30% | The warning threshold has been reached. |
| Gray | No data | No quota data is available for the selected service. |

You can adjust the warning threshold in Settings. Yellow covers the next 20 percentage points above that threshold; higher values are green.

### Features

- **Live quota view:** Displays 5-hour and weekly windows, remaining percentages, reset date/time, and live countdowns for Codex, Claude Code, and Antigravity. Codex reset credits are shown when available.
- **Instant cache watcher:** Watches `%LOCALAPPDATA%\quota-panel\` via Windows `ReadDirectoryChangesW` with 0% idle CPU so updates from Claude or Antigravity status lines appear immediately.
- **Spam-protected low-quota alerts:** Sends at most one Windows tray notification per `(provider, window, reset_cycle)` when remaining quota drops to or below the warning threshold (toggleable in Settings).
- **Diagnostics view:** Inspect discovered CLI paths, last query latency (ms), error details, and live RAM usage from the tray context menu or Settings.
- **Bilingual UI & startup integration:** Instant Turkish/English switching and one-click **Start with Windows** (`HKCU\...\Run` with `--startup` for low startup impact).

### Requirements & installation

- **OS:** Windows 10 or Windows 11 (64-bit; native Acrylic backdrop requires Windows 11 22H2+).
- **Build:** [Rust toolchain](https://rustup.rs/) (`rustc` and `cargo`, MSVC target).
- Install and sign in to the official CLI tools for the providers you want to monitor.

Clone and build from source:

```powershell
git clone https://github.com/suleymansametkaya/quota-panel-windows.git
cd quota-panel-windows
cargo build --release
```

The single portable binary is generated at `target\release\quota-panel.exe`. Launch it directly and optionally enable **Start with Windows** from Settings or the tray menu.

#### CLI subcommands

```powershell
quota-panel.exe --show          # Launch with the flyout immediately open
quota-panel.exe --startup       # Startup mode (instant cached tray icon, 60s delayed sequential refresh)
quota-panel.exe probe           # Query all enabled providers and print JSON
quota-panel.exe setup-claude    # Configure Claude Code statusLine capture
quota-panel.exe setup-agy       # Configure Antigravity CLI statusLine capture
```

### Connecting services

| Service | Setup |
| --- | --- |
| **Codex** | Sign in with the Codex CLI. The app discovers `codex.exe` automatically (`CODEX_BIN`, `PATH`, `%LOCALAPPDATA%\Programs\OpenAI\Codex\bin\codex.exe`, `npm`, or Appx) and reads limits from its local `app-server`. |
| **Claude Code** | Click **Connect Claude** in Settings (or run `quota-panel.exe setup-claude`). Existing custom status lines are never overwritten; quota appears after the first API response in a Claude Code session. |
| **Antigravity CLI** | Sign in with `agy.exe` (`AGY_BIN`, `PATH`, or `%USERPROFILE%\.gemini\bin\agy.exe`). The app reads the read-only `agy usage --output-format json` JSON response at most once per minute; **Connect AGY** (`setup-agy`) is also available for status-line capture. |

### Privacy & security

- All quota data is read strictly from local CLI sessions on your machine; credentials, tokens, and account IDs are never written to cache or exposed to the UI.
- Every JSON file and stream input is bounded to **1 MiB** and **64 nesting levels**, and local config/cache files under `%LOCALAPPDATA%\quota-panel\` are written atomically (`MoveFileExW`).
