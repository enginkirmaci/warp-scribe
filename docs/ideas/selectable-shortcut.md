# Seçilebilir Dikte Kısayolu (Windows + Linux)

> **Uygulama notu (2026-12-21):** Windows tarafı yalnızca `RegisterHotKey` kullanacak şekilde değiştirildi. Bu nedenle Windows'ta hold-to-talk, Right Alt ve AltGr yolu yoktur; bas-aç (toggle) davranışı geçerlidir, Windows varsayılanı `ctrl+shift+space` olur ve `right-alt`/Win kombinasyonları reddedilir. Linux'taki Right Alt ve hold davranışı bu dokümandaki gibidir. Aşağıdaki Windows hold/AltGr anlatımı tarihsel tasarım kaydıdır.

## Problem Statement

Windows'ta dikte tetikleyicisi fiziksel Right Alt'a sabit; kullanıcı başka bir tuş ya da modifier kombinasyonu (ör. `F9`, `Ctrl+Shift+Space`) seçemiyor. Linux'ta ise kısayol uygulama içinde değil, üretilen Hyprland snippet'inde sabit. **How might we** kullanıcının seçtiği tek tuş veya modifier kombinasyonunu, iki platformda da hold-to-talk olarak, tetikleyiciyi tüketerek ve Right Alt/AltGr güvenliğini bozmadan çalıştırabiliriz?

Bugünkü durum: Windows'ta `RightAltHook` / `RightAltMachine` (`windows_input.rs`) yalnızca fiziksel Right Alt'ı dinliyor; kanca olayları hiç tüketmiyor, AltGr'yi korumak için chord/iptal ve 350 ms eşik mantığı var. `RightAltHookConfig` yalnızca `Hold`/`Toggle` ve eşik taşıyor; `main.rs` varsayılan `Hold` ile başlatıyor. Ayar ve UI'da kısayol alanı yok; onboarding ve dokümanlar "Right Alt" diyor. Linux'ta `snippet.rs` Right Alt için Hyprland Lua üretiyor; uygulama Hyprland IPC kullanamaz ve config'i kendisi yeniden yükleyemez. Ayarlar 28 alanlı düz JSON (`schema_version: 1`), bilinmeyen anahtarları koruyor.

## Recommended Direction

**Tek seçilebilir tetikleyici (A yönü).** Yeni bir `shortcut` ayarı eklenir; varsayılan `right-alt` olur. Değer, iki platformun da anlayacağı normalize bir string'dir: modifier'lar sabit sırada (`ctrl`, `alt`, `shift`, `super`) ve tek bir tetikleyici tuş (`space`, `f9`, `right-alt`…). Geçersiz veya bilinmeyen değer uyarıyla varsayılana düşer; ayar yalnızca durgun (idle) durumda değiştirilebilir, take sırasında diğer ayarlar gibi reddedilir.

**Davranış.** Varsayılan dışındaki kısayollar **hold-to-talk**'tur: tetikleyici kombinasyon basılınca başlar, bırakılınca durur; hızlı dokunma Toggle değildir. Varsayılan `right-alt` seçiliyken mevcut davranış korunur: 350 ms eşik, temiz hızlı dokunmada Toggle, AltGr/chord iptali. **Right Alt/AltGr tüketilmez** (AltGr karakterleri çalışmaya devam eder); diğer kısayollarda tetikleyici tuş tüketilir, yani ön uygulamaya gitmez. Yalnızca harf/sayı gibi yazdırılabilir tek tuşlar reddedilir; tek başına F1–F24 ve benzeri özel/fonksiyon tuşları kabul edilir. Modifier-only kombinasyonlardan yalnızca `right-alt` desteklenir; diğer modifier-only seçimler reddedilir.

**Windows.** `RightAltHook` genelleştirilir: yapılandırılabilir modifier kümesi + tetikleyici tuş, hold başlat/durdur, tuş basımı/tekrarı/bırakılması ve gerekli modifier eşleşmesi. Tetikleyici tuşun basımı ve bırakılması kancada yutulur (`CallNextHookEx` çağrılmaz); modifier'lar normal akar, injected olaylar yine yok sayılır. Chord'da ekstra istenmeyen modifier/başka tuş varsa iptal edilir. `right-alt` için mevcut AltGr-güvenli, tüketmeyen yol korunur. Ayar değişince kanca durgun durumda yeniden başlatılır (uygulama yeniden başlatmak gerekmez). İşletim sisteminin ayırdığı kombinasyonlar (ör. `Ctrl+Alt+Del`, bazı `Win+…` kombinasyonları) yakalanamaz; kayıt sırasında uyarı verilir/reddedilir.

**Linux.** `snippet.rs` seçilen `shortcut` değerini gömülü Right Alt yerine üretir. `right-alt` seçiliyken mevcut layout/AltGr duyarlı, tüketmeyen üretim aynen kalır. Diğer kombinasyonlar için Hyprland bind'ı modifier + tuş olarak üretilir; basışta `start`, bırakışta `stop` çalışır ve bind tüketir. Uygulama Hyprland'i yeniden yüklemez; Ayarlar seçimden sonra "Hyprland'i yeniden yükle" notu gösterir. Genel kombinasyonlarda mevcut Hyprland kullanıcı bind'ları bilinmediği için çakışma uyarısı verilir; snippet yalnızca bilinen eski `ALT + Alt_R` çakışmasını ele alır.

**Ayarlar ve arayüz.** Settings → General içinde "Dictation shortcut" satırı: mevcut kısayolu gösterir, "Kaydet" butonuyla bas-ve-yakala moduna girer (Escape iptal eder), geçersiz/çakışmalı seçimde satır içi hata gösterir. Onboarding, dokümanlar ve hata metinleri "Right Alt" yerine "seçili kısayol (varsayılan Right Alt)" der. Durum/overlay metinleri kısayol adını göstermez.

## Key Assumptions to Validate

- [ ] Windows kanca dışındaki kullanıcılar için tetikleyici tuşu yutmak, modifier'ları geçirmek yeterince güvenli; özellikle `Alt+…` kombinasyonlarında ön uygulamada menü açılması gibi yan etkiler kabul edilebilir veya kombinasyon kayıt sırasında uyarılır. Nasıl: sahte hook olaylarıyla birim testleri + Windows'ta gerçek uygulamada manuel kontrol.
- [ ] Genelleştirilmiş kanca Right Alt/AltGr'yi bozmuyor; varsayılan `right-alt` ile mevcut hold/tap ve chord iptali birebir korunuyor. Nasıl: mevcut Right Alt testlerinin tamamı + yeni kombinasyon testleri.
- [ ] Hyprland, seçilen kombinasyonu tüketen press/release bind'ı olarak doğru üretiyor ve `start`/`stop` komutlarını sırayla çalıştırıyor; layout farkları ve AltGr bozulmuyor. Nasıl: snippet golden testleri + sahip onaylı gerçek Hyprland oturumu.
- [ ] Uygulama içi bas-ve-yakala, Hyprland'in zaten yakaladığı kombinasyonlar dışında kullanıcı girdisini görüyor; Escape iptal ediyor ve yanlışlıkla kısayolu tetiklemiyor. Nasıl: headless GPUI probe + manuel Linux oturumu.
- [ ] Normalize kısayol string'i Windows VK ve Linux keysym eşlemelerine kayıpsız çevriliyor (`F9`, `Space`, `Ctrl`, `Shift`…); düzen bağımlı tuşlarda (harf/sayı) beklenen fiziksel tuş anlamı korunuyor. Nasıl: iki platformun eşleme tabloları için birim testleri.
- [ ] Ayar değişikliği Windows'ta durgun durumda kancayı güvenle yeniden başlatıyor; kısayol yalnızca core'daki mevcut başlat/durdur yollarını tetikliyor ve finalising sırasında yeni take başlatmıyor. Nasıl: controller/ayar testleri + varsayılan dışı kısayolla manuel take.

## MVP Scope

- **Ayar:** `shortcut` alanı (varsayılan `right-alt`), normalize/formatla/doğrula; `FIELDS` güncellemesi; bilinmeyen/geçersiz değerde uyarı ve varsayılan; idle dışında değişiklik reddi; AGENTS/doküman güncellemesi.
- **Windows:** kancayı yapılandırılabilir tetikleyiciyle genelleştir; yalnızca Right Alt dışındaki kısayollar için hold, tüketme, modifier eşleşmesi, injected/chord filtreleri; Right Alt özel yolu korunur; ayar değişince kancayı yeniden başlat; loglama.
- **Linux:** `snippet.rs` seçilen kombinasyonu üretir; Right Alt özel yolu korunur; diğer kısayollar tüketen hold bind'ı; değişiklikte reload notu; oluşturulan dosya yolu değişmez.
- **UI:** Settings → General "Dictation shortcut" satırı; bas-ve-yakala, Escape iptal, geçersiz/çakışmalı seçim uyarısı, mevcut değerin gösterimi; onboarding/doküman metinlerinin güncellenmesi.
- **Testler:** kısayol parse/validasyon/format; Windows state machine kombinasyon/tüketme/AltGr; snippet golden; controller ayar/iptal; headless UI yakalama; gerçek Windows ve Hyprland manuel kontrolleri (sahip destekli, otomatik test değil).
- **Manuel kabul:** Windows'ta varsayılan Right Alt ve seçilen `Ctrl+Shift+Space`/`F9` hold çalışır, tetikleyici ön uygulamaya yazmaz, AltGr bozulmaz; Linux'ta seçilen kombinasyon snippet'e yazılır, Hyprland reload sonrası hold çalışır, varsayılan Right Alt ve AltGr eski gibi kalır.

## Not Doing (and Why)

- `RegisterHotKey`'i ana mekanizma yapmak — hold-to-talk ve basış/bırakış kontrolü vermiyor, sistem kısayollarıyla çakışıyor; mevcut düşük seviye kanca genişletiliyor.
- Tek başına harf/sayı veya yazdırılabilir tuş kısayolu — kullanıcı yazarken sürekli tetiklenir; yalnızca modifier'lı kombinasyonlar ve yazdırmayan özel/fonksiyon tuşları.
- Right Alt dışında modifier-only kısayollar — Ctrl/Shift/Alt tek başına yazma ve sistem davranışını bozar.
- Seçili kısayol için Toggle modu — sahip yalnızca Hold istedi; yalnızca Right Alt'ın mevcut hızlı dokunma Toggle'ı istisna olarak kalır.
- Right Alt/AltGr'nin tüketilmesi — AltGr karakterlerini kırar; varsayılan kısayol için tüketmeyen özel yol korunur.
- Birden fazla kısayol profili, uygulama başına kısayol veya fare düğmesi — tek global tetikleyici; kapsamı dar tutar.
- Linux'ta Hyprland IPC / otomatik reload veya native kanca — uygulama sınırları ve AGENTS gereği yasak.
- Enjeksiyon/paste, motor seçimi veya finalising davranışını değiştirmek — bu fikrin dışında.
- Linux kullanıcısının mevcut Hyprland bind'larını otomatik algılamak/silmek — uygulama kullanıcı config'ini bilemez ve değiştirmemeli; yalnızca uyarı.

## Open Questions

- Varsayılan dışı kısayollarda hold başlangıcı için eşik olsun mu? (Öneri: hayır, basışta başla; yalnızca Right Alt 350 ms eşiğini korusun.)
- `Alt` veya `Win` içeren kombinasyonlarda yalnızca tetikleyici tuşun tüketilmesi yeterli mi, yoksa bu modifier'lar için ek uyarı/kısıt mı gerekli? (Öneri: kayıt sırasında uyarı; `Ctrl`/`Shift` kombinasyonlarını öne çıkar.)
- Linux'ta bas-ve-yakala, Hyprland'in yakaladığı bir kombinasyonu göremezse ne olmalı? (Öneri: satır içi "bu kombinasyonu seçemiyorum, boş bir kombinasyon dene" mesajı; metin alanı ekleme.)
- `shortcut` ayarı Windows'ta hemen mi uygulanmalı, yoksa uygulama yeniden başlatmayı mı gerektirmeli? (Öneri: durgun durumda kancayı yeniden başlat, hemen uygula.)
- Ayarlar'da kısayol satırı General mı Dictation mı olmalı? (Öneri: General; onboarding'deki "Right Alt" kartı "seçili kısayol" olarak güncellenir.)
- Kısayol string'inin kanonik yazımı (küçük harf `ctrl+shift+space` mi, görünen `Ctrl+Shift+Space` mi) ve Windows VK ↔ Linux keysym eşleme tablosunun sahibi kim olacak? (Öneri: ayar küçük harf normalize, UI'da başlık biçimi.)
