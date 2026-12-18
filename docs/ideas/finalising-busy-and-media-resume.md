# Finalising Görünürlüğü, Girdi Kapısı ve Medya Dönüşü

## Problem Statement

Kullanıcı yerel Whisper Medium ile dikte ederken (ve uzun süren her finalizasyonda) sonucun ne zaman geleceğini göremiyor: overlay "Listening…" olarak kalıyor, Right Alt'a tekrar basınca ilk take'in transkripsiyonu bitince yeni bir dinleme başlıyor ve duraklatılan medya transkripsiyon bitene kadar duraklı kalıyor. Kullanıcı tr/en karışık dikte için yeni bir dil seçici istemiyor; mevcut `auto` yeterli. **How might we** finalising'i görünür ve girdiye kapalı bir durum yapıp medyayı mikrofon kapanınca 2 sn sonra transkripsiyondan bağımsız geri verirken, iki motorda da bunu yeni dil UI'ı olmadan nasıl sağlarız?

Bugünkü kod: overlay'de `Transcribing…` modu zaten var (`src/overlay.rs`), ancak `cmd_stop` `Session::stop().await` içinde drain boyunca controller'ı blokluyor; faz host'a hiç yayılmıyor. Right Alt finalizasyon sırasında `start`/`stop` komutları kuyruğa giriyor, drain bitip faz `Idle` olunca işleniyor ve yeni take başlıyor. Medya `schedule_media_release` ile ancak `session.stop()` döndükten sonra (+2 sn gecikmeyle) bırakılıyor. `language=auto` yerel Whisper'da zaten destekleniyor; `secondary_languages`/`multilang_mode` Scribe'a özgü.

## Recommended Direction

**Async finalizasyon (seçilen yön).** `stop` iki aşamaya ayrılır: (1) capture-end — kaynak durur, `Finalising` fazı hemen yayınlanır, controller komut almaya devam eder; (2) finalizasyon arka plan görevinde sürer — tail drain, commit/enjeksiyon, geçmiş, spool settle ve sonuç. Controller finalizasyonu pump/event ile izler ve tamamlanınca `Done`/`Copied`/`NoSpeech`/`Error` sonucunu yayınlar. Controller bloke olmadığı için `Finalising` sırasında gelen `Start`/`Toggle` anında reddedilir; komut kuyruğa girip ilk take bitince ikinci bir dinleme başlatmaz. `Stop` bu fazda idempotenttir.

**Overlay.** `Transcribing…` kartı finalizasyon başlar başlamaz gösterilir ve sonuç gelene kadar görünür kalır. Yerel final 5 sn'yi aştığında mevcut 5 sn'lik watchdog kartı gizlememeli: finalizasyon sırasında periyodik heartbeat yayınlanır (tercih) ya da `Finalising` için watchdog muafiyeti tanımlanır; watchdog kaydırmak yerine heartbeat yeğlenir.

**Medya.** Kaynak gerçekten kapandıktan sonra tetiklenen bir capture-end sinyali (normal stop, doğal kaynak bitişi ve hata/abort yolları) controller'a medyayı 2 sn sonra bırakmasını söyler. Böylece medya transkripsiyon sürerken döner; mikrofon kapalı olduğu için tail'e ses karışmaz. `pause_media = false` ve crash-ticket kurtarma davranışı değişmez.

**Dil.** Yeni dil seçici/girdisi yok. Yerel Whisper'da iki dilli kullanım `language = "auto"` ile yapılır; sabit kod (`tr`) seçilirse o dil pinlenmeye devam eder. Scribe'ın mevcut `language` + `secondary_languages` + `multilang_mode` alanları aynen kalır. Doküman/ipucu, tr/en karışık dikte isteyen yerel kullanıcıya `auto`yu söyler; davranış kodu ve UI değişmez.

**Kapsam.** Bu davranışlar Scribe ve Whisper için ortaktır. Bulut reconnect/fallback, model seçimi, ses kalitesi ve motor semantiği değişmez.

## Key Assumptions to Validate

- [ ] `stop`'un iki aşamaya ayrılması başarısız take WAV'ı, retry-last, spool settle, commit sırası, geçmiş ve hata yayınını bozmaz. Nasıl: sahte oturum + yavaş scripted provider ile yeni oturum/controller testleri; mevcut session/control/whisper test paketi.
- [ ] Controller finalizasyon sırasında status, settings ve quit'i işlemeye devam ederken tek aktif take kuralı korunur; `Start`/`Toggle` reddi anında döner. Nasıl: `Finalising` sırasında komut gönderen controller testi ve CLI/door busy yanıtı testi.
- [ ] Faz `Finalising` host'a/kapıya drain başlamadan ulaşır ve 5 sn watchdog uzun yerel finalde `Transcribing…` kartını gizlemez. Nasıl: headless host/overlay probe'u (sahte yavaş final + heartbeat) ve status cache testi.
- [ ] Capture-end sinyali kaynak gerçekten durduktan sonra gelir; medya 2 sn sonra dönerken tail hâlâ doğru işlenir; doğal bitiş ve hata yolları da aynı sinyali kullanır. Nasıl: sahte media + sahte kaynak/oturum testleri; gerçek MPRIS yok.
- [ ] `language=auto` yerel Whisper'da tr/en karışık pratik kullanımda kabul edilebilir; mevcut sabit dil davranışı bozulmaz. Nasıl: kısa manuel gerçek-model smoke (sentetik veya sahip sesi, otomatik test değil) + dil ayarı testleri.
- [ ] Async finalizasyon sırasında `quit`/`cancel` güvenli: sonuç gelmeden WAV silinmez, süreç asılı kalmaz ve çift commit oluşmaz. Nasıl: quit/cancel finalizasyon testleri.

## MVP Scope

- **Core/oturum:** capture-end ve finalizasyon ayrımı; `Finalising` fazının sonuç gelene kadar korunması; finalizasyon tamamlanma olayının controller pump'ına teslimi; hata/WAV/retry/timeout semantiğinin korunması; `Stop` idempotent, `Start`/`Toggle` `Finalising` sırasında ret.
- **Görünürlük:** `Finalising` fazının hemen status cache + host'a yayılması; overlay'in `Transcribing…` göstermesi ve uzun yerel finalde görünür kalması (heartbeat); `Done`/`Copied`/`NoSpeech`/`Error` geçişlerinin bugünkü gibi kalması.
- **Medya:** capture-end hook'u; medyanın kaynak kapandıktan 2 sn sonra bırakılması; normal stop, doğal kaynak bitişi ve hata yollarında aynı davranış; held-player özetlerinin güncellenmesi.
- **Dil:** kod/UI değişikliği yok; yerel Whisper `auto` ile çalışır; Scribe alanları korunur; yalnız gerekirse doküman/ipucu netleştirilir.
- **Testler:** finalizasyon sırasında ikinci start'ın reddi; async completion; medya release zamanlaması; doğal bitiş/hata; overlay/watchdog; mevcut iki motor testleri. Otomatik testlerde gerçek model, mikrofon, MPRIS, API yok.
- **Manuel kabul:** yerel Whisper Medium ile take al; durdur; overlay `Transcribing…` görünür ve 5 sn'den uzun sürse de kaybolmaz; finalizasyon sırasında Right Alt'a bas → yeni dinleme başlamaz; medya kayıt bitiminden ~2 sn sonra döner, transkripsiyon devam eder; `language=auto` ile tr/en dikte denenir.

## Not Doing (and Why)

- tr/en için ayrı seçici, çoklu dil alanı veya dile sınırlı tespit — sahip yeni dil UI'ı istemiyor; yerel `auto` yeterli.
- İkinci Right Alt basışını kuyruğa alıp ilk take bitince otomatik başlatmak — istenen "yeni kayıt olmasın"; yalnızca ilk take beklenir.
- Yalnızca Right Alt snippet'ı veya CLI'da kontrol — yarış koşulu ve diğer istemcileri kapsamaz; karar core'da olmalı.
- Yalnızca overlay/status yamasıyla senkron stop'u korumak (A yönü) — controller bloke kalmaya devam eder; seçilen async yönü status/quit/settings'i de canlı tutar.
- Medyayı 2 sn beklemeden hemen bırakmak — sahip kayıt bitiminden 2 sn sonra dönmesini seçti.
- Yerel çıkarımı iptal eden bir abort callback'i — whisper-rs 0.16'daki güvenli callback sorunu nedeniyle yok; finalizasyon mevcut drain/timeout sınırıyla tamamlanır.
- Bulut reconnect/fallback, model listesi, ses kalitesi, gerçek çeviri özelliği — bu fikrin kapsamı dışında.

## Open Questions

- Finalizasyon sırasında `quit` veya `cancel` geldiğinde aktif finalizasyon beklensin mi (sınırlı süre) yoksa WAV başarısız olarak spool'da bırakılıp hemen çıkılsın mı? (Öneri: kısa bekleme; sonuç yoksa WAV'ı spool'da bırak.)
- Doğal kaynak bitişi (max session) ve hata yollarında medya dönüşü aynı capture-end sinyaliyle mi yönetilsin? (Öneri: evet.)
- `Finalising` sırasında Right Alt reddi kullanıcıya sessizce mi yansımalı, yoksa kısa bir "hâlâ yazıya dökülüyor" bildirimi mi? (Öneri: sessiz; overlay zaten `Transcribing…`.)
- Uzun finalde kart görünürlüğü heartbeat ile mi, yoksa `Finalising` için watchdog muafiyetiyle mi çözülsün? (Öneri: heartbeat; watchdog'u zayıflatmadan.)
- `language=auto` tercihi Settings metninde yeterince açık mı, yoksa yalnız sorun giderme dokümanına bir satır mı eklenmeli? (Öneri: doküman; UI değişikliği yok.)
