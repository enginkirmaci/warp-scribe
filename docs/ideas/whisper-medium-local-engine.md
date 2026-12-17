# Whisper Medium — Yerel Dikte Motoru

## Problem Statement
warp-suite kullanıcısı warp-scribe'te dikte için yalnızca ElevenLabs Scribe bulut yoluna sahip; API anahtarı olmayan ya da ağa çıkmadan/gizli çalışmak isteyen kullanıcı için bir yol yok. Kullanıcı, ilk açılıştan ya da Ayarlar'dan seçtiği yerel Whisper Medium motoruyla hem canlı (önizleme + final) hem toplu dikte edebilsin — mevcut bulut yolunu bozmadan, günlük kullanımda akıcı, sesin cihazdan çıkıp çıkmadığı konusunda dürüst kalarak.

## Recommended Direction
**Motor seçimi.** Yeni ürün kararı tek: dikte motoru seçilebilir. `engine` ayarı `elevenlabs` (varsayılan; bugünkü davranış aynen) ya da `whisper` (yerel Whisper Medium). Ayarlar düz snake_case ve `schema_version: 1` kalır, bilinmeyen anahtarlar korunur. Bulut yolu değişmez; yerel yol API anahtarı istemez. `keyterms` yerelde Whisper `initial_prompt` hotwords'ü olur; `language` kullanıcının ayarı olarak geçer — varsayılan `auto` Whisper'ın kendi algılamasına bırakılır, sabit kodlar (`tr`, `en`…) aynen kullanılır; MVP'de dil zorlanmaz. Geçmiş ve durum satırı motoru/modeli kaydeder (`whisper-medium`).

**Yerel motor warp-scribe'ın içinde, tek süreçte.** Rust + whisper.cpp (ggml) süreç içinde çalışır; mevcut `TranscriptionProvider` / `LiveSession` seam'ini uygular. Canlı yol notlardaki durum makinesini mevcut 16 kHz mono 100 ms akışı üzerinde sabit varsayılanlarla işletir: son 0,6 sn RMS < 0,01 (≥1,0 sn tampon, ≥0,35 sn konuşma) → final; en uzun parça 25 sn; her 5 sn ses için son 8 sn'lik pencereden `beam_size=1` önizleme; final `beam_size=5`, `temperature=0`, sıcaklık fallback'i yok, `condition_on_previous_text=False`, sessizlik kapısı (whisper.cpp VAD'ı mevcutsa ek); prompt = `keyterms` + son 30 normalize bağlam kelimesi; overlap 0. Önizleme yalnızca açık segmenti/overlay'i günceller, transkripte girmez; final'ler sırayla enjekte edilir. `stop_and_drain` kalan tamponu (≥0,5 sn ve konuşma kapısı geçtiyse) final yazar. Toplu yol (`transcribe --file`, `retry-last`, başarısız kayıt kurtarma, `--mode realtime` dosya testi) aynı modeli kullanır. Tek worker + final önceliği; biriken önizleme istekleri tek isteğe indirgenir; sınırlı girdi kuyruğu/geri basınç. İş parçacığı bütçesi otomatik (ör. en fazla 16), MVP'de ayar değil.

**Model: yalnızca medium, q8_0, istek üzerine indirilir.** Tek pinlenmiş ggml medium `q8_0` dosyası (~0,8 GB; f16 ~1,5 GB) — 8-bit kuantizasyon Intel CPU'larda genelde daha hızlı/uyumlu; dosya adı ve sağlama toplamı uygulamada sabitlenir. `~/.warp/scribe/models/` altına atomik `.part` + sağlama toplamı ile iner; aynı dosyayı elle koymak çevrimdışı kullanımı açar. İndirme kendiliğinden başlamaz: Ayarlar'da açık bir "İndir" eylemi, ilerleme ve "hazır" durumu vardır; model yoksa/doğrulanmadıysa yerel dikte başlamaz ve cümle söylenir. Model yöneticisi, small/base/turbo ya da dosya seçici yok.

**Ayarlar ve görünürlük.** Ayarlar → Dikte panosu motora özgü alanları gösterir: `elevenlabs` seçiliyken bugünkü Scribe ayarları; `whisper` seçiliyken model durumu/indirme, dil ve hotwords (`keyterms`) — Scribe'a özgü model/commit/VAD/çoklu dil vb. alanlar yerelde gizlenir. Motor seçimi sonrası eksik gereksinim (bulut için anahtar, yerel için model) aynı panoda görünür ve ilgili alana yönlendirir. Durum ve overlay hangi motor/modelin çalıştığını gösterir (ayak izi büyümez); gizlilik dokümanı "ses yalnızca ElevenLabs yolunda cihazdan çıkar, yerel yolda hiç ağa gitmez" der. `doctor`/`verify-key` bulut denetimleri olarak kalır; motor yerelken `doctor` model varlığı/boyut/sağlama toplamı ve CPU/thread durumunu raporlar, anahtar yokluğu bilgi notudur, hata değil.

**Yedek yalnızca retry'da; take ortasında reconnect.** Yeni boolean ayar `fallback_to_local` (varsayılan `false`), yalnızca `engine = elevenlabs` iken anlamlı. Take ortasında bağlantı koparsa bugünkü bulut reconnect davranışı çalışır; yerel motor take ortasında devralmaz. `fallback_to_local = true` iken yedek yalnızca başarısız take'in retry'ında devreye girer: spool'daki WAV'ın UI Retry / `retry-last` çözümü, kurulu ve doğrulanmış yerel medium modeliyle yapılır. Model yoksa/doğrulanmadıysa retry bugünkü gibi davranır. Yerel retry da başarısız olursa WAV spool'da kalır, hata gösterilir; otomatik bulut denemesi yapılmaz. Take başında bulut hatası yerelle kurtarılmaz; sessiz motor değişimi yoktur; geçmiş `retry-last` + `whisper-medium` kaydeder.

**İlk açılışta motor seçimi.** Onboarding'de "Bulut (ElevenLabs)" / "Yerel (Whisper Medium)" seçimi yer alır; mevcut `engine` değeriyle açılır, taze kurulumda `elevenlabs` seçilidir. Seçim `engine` ayarına yazılır; Skip onboarding'i tamamlanmış saymaz ama seçilen motor ayarda kalır. Bulut seçiliyken bugünkü akış aynen sürer (anahtar, addon, snippet, doctor) ve gizlilik/ücret metni sesin ElevenLabs'e gittiğini söyler. Yerel seçiliyken:

- API anahtarı kartı atlanır; anahtar istenmez, verify-key çağrılmaz. Anahtar alanı yalnızca bulut seçilince görünür.
- Gizlilik açıklaması "ses cihazdan çıkmaz, ağa gitmez; API anahtarı gerekmez, bulut kredisi tüketmez" der; addon, snippet, diagnostics ve autostart adımları aynı kalır.
- Model kartı durumu (yok / indiriliyor % / hazır), "İndir" eylemi ve hatada yeniden denemeyi gösterir; indirme `PanelServices` seam'inden GPUI dışı arka planda yürür (headless probe'larda sahte indirici).
- Finish koşulu: yerel model hazır + addon (loaded veya restart-needed) + snippet; API anahtarı gerekmez. Bulut seçiliyse eski koşul (anahtar + addon + snippet) aynen kalır. Eksikler aynı cümleyle listelenir; Skip yolu her iki motorda açık kalır.

Onboarding Settings → General → Open setup'tan yeniden açıldığında mevcut motorla gelir; seçim değiştirilirse `engine` güncellenir ve koşullar yeni motora göre hesaplanır. Ayarlar'da motoru değiştirmek onboarding'den bağımsız çalışır.

## Key Assumptions to Validate
- [ ] whisper.cpp medium q8_0, CPU'da günlük canlı dikteyi akıcı kılar: önizlemeler taze, birkaç dakikalık take'te kuyruk büyümez, final gecikmesi birkaç saniye. Nasıl: kabul sırasında notlardaki 41,2 sn'lik kayıt ve gerçek canlı denemeler (ayrı bench fazı yok). Ölümcül sinyal: kuyruk büyür veya final gecikmesi notlardaki +7–8 sn'nin ~2 katını aşar → önizleme seyreltme/kuantizasyon veya yerel canlıyı geri çekme.
- [ ] ~0,8 GB indirme, 1,6 GB sınıfı RAM ve CPU yükü, yereli açıkça seçen warp-suite kullanıcıları için kabul edilebilir. Nasıl: doküman gereksinimleri söyler; sahip + birkaç kullanıcı dener. Yerel opt-in olduğu için maruz kalma sınırlı.
- [ ] Seam, yereli anahtarsız çalıştırırken bulut yolunu bozmaz (canlı, batch, retry, CLI). Nasıl: iki motor için sağlayıcı/oturum testleri + anahtarsız bağlantı testi.
- [ ] Taze HOME'da yerel motoru seçen kullanıcı anahtarsız onboarding'i bitirebilir; bulut yolu ve mevcut T32 probe'ları bozulmaz. Nasıl: sahte indiriciyle headless onboarding probe'ları (yerel: anahtarsız Finish; bulut: anahtar zorunlu) + taze HOME manuel deneme.
- [ ] `keyterms` + varsayılan `language=auto` günlük kullanımda yeterli terim kalitesini verir (Rust, Warp, DevOps, GitHub…). Nasıl: kabul kaydı kullanıcının varsayılan ayarlarıyla; notlardaki sabit `tr` sonuçları referans, `auto` ayrı gözlenir.
- [ ] Önizleme/final ayrımı mevcut enjeksiyona temiz oturur: yalnızca Committed fcitx'e gider; önizleme preedit/overlay'i günceller, transkripte eklenmez. Nasıl: sahte yerel motorla oturum testleri + headless UI probe.

## MVP Scope
- **Ayarlar/CLI:** `engine` (`elevenlabs` | `whisper`, varsayılan `elevenlabs`), `fallback_to_local` (varsayılan `false`); tüm belge doğrulanır; `settings get/set`, `status` motor/model gösterir. Ayarlar panosunda motor seçimi, model indirme durumu ve yedek anahtarı (yalnızca bulut motoru seçiliyken etkin); seçim sonrası eksik gereksinim (anahtar/model) aynı panoda görünür.
- **Yerel motor (core, GPUI'siz):** süreç içi whisper.cpp/ggml medium; canlı durum makinesi (notlardaki sabit değerler, 100 ms akış) + toplu yol; anahtarsız; `LiveSession`/`TranscriptionProvider` seam'i; iş parçacığı otomatik.
- **Model teslimi:** pinlenmiş ggml medium q8_0'un istek üzerine indirilmesi (ilerleme, `.part` + sağlama toplamı, `~/.warp/scribe/models/`), elle önceden koyma desteği; model yoksa net cümleyle ret.
- **Onboarding/doctor:** onboarding'e motor seçimi (Bulut / Yerel; mevcut `engine` ile açılır) ve koşullu kartlar: bulutta mevcut anahtar/addon/snippet akışı, yerelde anahtarsız model indirme + addon/snippet; Finish koşulları motora göre; model indirmesi `PanelServices` seam'inden yürür; Skip davranışı değişmez. `doctor`/`verify-key` bulut denetimleri; yerel motor için model/boyut/sağlama toplamı + CPU hazırlığı; anahtar bilgi notu.
- **Retry yedeği:** `fallback_to_local = true` ve `engine = elevenlabs` iken başarısız take'in retry'ı (UI Retry / `retry-last`, spool WAV) kurulu/doğrulanmış yerel modelle; model yoksa bugünkü davranış; yerel retry başarısız olursa WAV spool'da kalır, hata gösterilir, otomatik bulut denemesi yok. Take ortasında reconnect korunur. Varsayılan kapalı; geçmiş motoru yazar.
- **Görünürlük/dokümanlar:** durum/overlay motor/model göstergesi; gizlilik, yapılandırma, CLI, README, sorun giderme güncellenir; onboarding/ayar kopyası "tek sağlayıcı" ifadesinden motor seçimine güncellenir; geçmiş `whisper-medium` taşır.
- **Testler:** saf durum makinesi birim testleri (sessizlik, konuşma kapısı, 25 sn, önizleme kadansı, final/önizleme ayrımı, flush); sahte yerel motorla seam/oturum; anahtarsız oturum; retry yedeği; ayar doğrulama; yerel HTTP sunucusuyla indirici; CLI/doctor; onboarding probe'ları (yerel: anahtarsız Finish, bulut: değişmedi, Skip); headless UI probe. Otomatik testlerde canlı API/mikrofon yok. Manuel kabul: notlardaki senaryolar (41,2 sn canlı, 8–15 sn sessizlik → çıktı yok, toplu, durdurma flush'ı).

## Not Doing (and Why)
- Ayrı ölçüm/bench fazı — sahip yüzeyi seçti; risk kabul sırasında test edilir.
- Model merdiveni (small/base/turbo, başka kuantizasyon) — şimdilik yalnızca medium q8_0.
- Yerel için ayrı onboarding sayfası/akışı — aynı sayfada motor seçimi ve koşullu kartlar yeterli; adımların sırası yeniden kurgulanmaz.
- Take başında otomatik yedek, take ortasında yerel devralma, varsayılan açık yedek, retry'da otomatik bulut denemesi — yedek yalnızca retry'da ve ayarla.
- Ses overlap'i, 30 kelimeden uzun bağlam, `condition_on_previous_text=True`, sıcaklık fallback'i, "streaming" iddiası — notların kanıtlanmış varsayılanları; Whisper streaming değil.
- Modeli depoya/pakete gömme, 1,5 GB'lık bundle — istek üzerine indirme.
- "Sadece yerel" ayrı bulut-yasak modu — `engine=whisper` zaten bulut kullanmaz; ayrı mod sonraya.
- Sabit `tr` zorlaması — dil ayarı kullanıcıya ait; varsayılan `auto`.

## Open Questions
- Yerel seçilince Finish için modelin indirilmiş olması şart mı, yoksa "sonra indir" ile bitirilebilir mi? (Öneri: şart; Skip zaten açık.)
- İndirme başlatma: Ayarlar'daki/model kartındaki açık "İndir" mi, motor seçilince otomatik mi? CLI'da ayrı komut olacak mı? (Öneri: açık buton; CLI'da doctor durumu.)
- `keyterms` dışında ayrı bir hotwords alanı gerekli mi? (Öneri: hayır.)
- Model yolu kullanıcı tarafından değiştirilebilir olmalı mı? (Öneri: sabit dizin + elle koyma; dosya seçici yok.)
