# `velour` — Wayland Akıcılık, Kare Zamanlama ve Toolkit Birleştirme Katmanı

> **Amaç:** Linux (öncelikli hedef: `niri` + Wayland + 144Hz) üzerinde GTK, Qt ve Electron uygulamalarının girdi, kaydırma (scroll), kare zamanlama ve önceliklendirme davranışlarını tek bir akıcı standartta birleştirmek; oyun ve tam ekran uygulamalara sıfır ek gecikme (input lag) ile şeffaf biçimde devreden çıkmak.

---

## 1. Gerçekçi Sınırlar ve Temel İlke

- **Yapılmayacak olan:** Her uygulamanın kendi iç C++/JS/layout kodunu başka bir UI framework'üne çevirmek (pratikte mümkün değildir).
- **Yapılacak olan (macOS `Core Animation` / `WindowServer` yaklaşımı):** Uygulamaların koduna dokunmadan **uygulama ↔ compositor arasındaki protokol, kare zamanlama, scroll fiziği ve CPU/GPU öncelik katmanını** devralmak.
- **Kırmızı çizgiler:**
  - Piksel/buffer kopyalaması **yok** (`dmabuf` ve `wl_shm` zero-copy pass-through).
  - Klavye, mouse hareketi (`motion`) ve tıklamalara (`button`) tamponlama **yok** (doğrudan iletim).
  - Oyunlar, Steam/Proton ve tam ekran `VRR` pencereleri **otomatik bypass** edilir.

---

## 2. Hedef Donanım & Yazılım Ortamı

- **OS / Çekirdek:** CachyOS (`linux-cachyos`), `scx_lavd --autopilot`, `ananicy-cpp`
- **Compositor:** `niri` (`1920x1080 @ 144.420 Hz`, `variable-refresh-rate on-demand=true`)
- **Donanım:** Intel Core i7-13620H (P-core + E-core) + NVIDIA GPU (`envycontrol: nvidia`)
- **Dil / Teknoloji:** Rust (`wayland-server`, `wayland-client`, `nix`/`rustix`, `tokio` veya `calloop`)

---

## 3. Mimari (3 Ana Modül)

```text
+---------------------------------------------------------------+
|                  GTK / Qt / Electron Uygulamaları             |
+-------------------------------+-------------------------------+
                                | WAYLAND_DISPLAY=velour-0
                                v
+---------------------------------------------------------------+
|  [2] velour-proxy (Zero-Copy Wayland Protokol Proxy'si)       |
|   - wl_surface::frame 144Hz pacing                            |
|   - wl_pointer::axis -> 144Hz Spring/Inertia Scroll Motoru    |
|   - Klavye / Motion / Click -> 0 gecikmeli pass-through       |
|   - Oyun / Bypass listesi -> Tam şeffaf iletim                |
+-------------------------------+-------------------------------+
                                | WAYLAND_DISPLAY=wayland-1
                                v
+---------------------------------------------------------------+
|                         niri Compositor                       |
+-------------------------------+-------------------------------+
                                ^
                                | niri msg -j event-stream
+-------------------------------+-------------------------------+
|  [1] velour-qos (Odak & Thread Önceliklendirme Daemon'ı)      |
|   - Odaktaki pencere PID + UI/render thread'lerini öne al     |
|   - Arka plan ağır işleri bastır (ananicy-cpp ile uyumlu)     |
+---------------------------------------------------------------+

+---------------------------------------------------------------+
|  [3] velour-hooks (Toolkit Ayar & Eklenti Katmanı)            |
|   - GTK3/GTK4: GSK_RENDERER, global animasyon/CSS kuralları   |
|   - Qt5/Qt6: QStyle / QPA eklentisi ile tek easing & scroll   |
|   - Electron/Chromium: Wayland + GPU raster + scroll profili  |
+---------------------------------------------------------------+
```

---

## 4. Aşamalı Geliştirme Planı

### Faz 0 — Altyapı ve Ölçüm (1–2 gün)
- [ ] Proje dizini içinde Rust Cargo workspace kurulumu (`velour-qos`, `velour-proxy`, `velour`, `velour-common`).
- [ ] Ölçüm ve doğrulama araçlarının hazırlanması (`wayland-debug` / `WAYLAND_DEBUG=1` filtreleri, frame-callback zaman sapması ölçümü, `wev` ile girdi gecikmesi doğrulaması).
- [ ] Referans test uygulamaları: 1 GTK4 (Nautilus/Files), 1 Qt6, 1 Electron (VS Code / Discord) penceresi.

### Faz 1 — `velour-qos`: Odak Tabanlı UI Önceliklendirme (Hızlı Kazanım)
- [ ] `niri msg -j event-stream` dinleyicisi ile aktif/odaktaki pencerenin `pid` ve `app_id` bilgisini anlık yakalama.
- [ ] Odaktaki sürecin ana thread ve GPU/render thread'lerine (`comm` / `/proc/<pid>/task/*` üzerinden `render`, `wayland`, `viz`, `compositor`, `ui` isim eşleşmesiyle) dinamik olarak yüksek CPU/IO önceliği verme.
- [ ] Odaktan çıkan bir önceki pencereyi normal önceliğe geri çekme.
- [ ] `scx_lavd` ve `ananicy-cpp` ile çakışma testi (özellikle oyunlar ve tarayıcılar için).

### Faz 2 — `velour-proxy`: Zero-Copy Wayland Proxy ve 144Hz Scroll Fiziği (Çekirdek)
- [ ] **Socket & Pass-through:** `velour-0` Unix socket'ini açıp gelen her istemci için üstteki gerçek `niri` socket'ine (`wayland-1`) birebir köprü kurma; `fd` (özellikle `dmabuf`, `shm`, `keymap`) aktarımını kayıpsız/kopyasız iletme.
- [ ] **Crash-safe tasarım:** Proxy çökerse uygulamaların veya `niri` oturumunun çökmemesi için izole başlatma ve `velourctl` ile anlık aç/kapat.
- [ ] **144Hz Scroll & Inertia Motoru:**
  - `wl_pointer.axis`, `axis_discrete`, `axis_value120`, `axis_source` olaylarını yakalama.
  - Mouse tekerleği (`wheel`) ve touchpad (`finger`) için ayrı fizik parametreleri:
    - Tekerlek tıklarını tek seferde zıplatmak yerine `144Hz` (`~6.94 ms`) `wl_surface.frame` tiklerine bölerek pürüzsüz interpolasyon.
    - Parmağı/tekerleği bırakınca yumuşak sönümleme (exponential decay / spring-damper).
    - Ters yönde hareket veya tıklama geldiğinde momentumu anında sıfırlama (sıfır "kaymaya devam etme" siniri).
- [ ] **Otomatik Bypass:**
  - `app_id` veya pencere başlığına göre oyunları (`steam_app_*`, `cs2`, `gamescope`, `xwayland-satellite` vb.) ve kullanıcının belirlediği uygulamaları scroll/efekt işleminden muaf tutma.

### Faz 3 — `velour-hooks`: GTK, Qt ve Electron İç Davranış Birliği
- [ ] **GTK3 / GTK4:**
  - Tüm GTK uygulamaları için standart animasyon süresi ve `cubic-bezier` / spring benzeri geçiş profili (`gtk.css` + `settings.ini`).
  - Gerekirse `LD_PRELOAD` ile `gtk_scrolled_window` kinetik kaydırma parametrelerini tek standarta çekme.
- [ ] **Qt5 / Qt6:**
  - `QProxyStyle` / küçük bir Qt eklentisi ile animasyon sürelerini, scroll adım hassasiyetini ve yumuşak kaydırma davranışını tek merkezden yönetme.
- [ ] **Electron / Chromium:**
  - Wayland native + GPU rasterization + smooth-scroll bayrak profili ve ortam değişkeni sarmalayıcısı.

### Faz 4 — CLI, Canlı Ayar ve Servisleştirme
- [ ] `velourctl` CLI:
  - `velourctl status` (aktif proxy bağlantıları, odaktaki uygulama QoS durumu, anlık 144Hz frame pacing)
  - `velourctl profile [smooth|snappy|gaming|off]`
  - `velourctl tune` (sürtünme, ivme, step büyüklüğü canlı ayarı)
  - `velourctl bypass add <app_id>`
- [ ] `systemd --user` servisleri (`velour-qos.service`, `velour-proxy.service`) ve `niri` başlangıç entegrasyonu.

---

## 5. Teknik Riskler ve Çözüm Stratejileri

| Risk | Etki | Önlem |
| :--- | :--- | :--- |
| Wayland protokol versiyon farkları (`wl_seat` v8/v9, `xdg_wm_base`, `fractional_scale`) | Bazı yeni uygulamalar proxy üzerinden açılmayabilir | Bilinmeyen/eklenti protokol mesajlarını ham byte + `fd` olarak doğrudan pass-through iletmek (generic proxy çekirdeği) |
| NVIDIA + `dmabuf` senkronizasyonu (`linux-dmabuf-v1`) | Takılma veya bozuk kare | Buffer içeriğine kesinlikle dokunmamak, sadece `wl_buffer` / `fd` referansını iletmek |
| Oyunlarda ek gecikme veya bozuk kamera kontrolü | Oynanış bozulur | `wl_pointer.motion` ve `relative-pointer` her zaman 0 tampon; ayrıca `steam_app_*` / fullscreen VRR pencereleri otomatik bypass |
| Scroll momentumunun istenmeyen anda devam etmesi | Kontrol kaybı hissi | Herhangi bir `button` tıklaması, `key` basımı veya ters yön `axis` olayında hız vektörünü anında sıfırlama |

---

## 6. Başarı Kriterleri

1. GTK4, Qt6 ve Electron uygulamalarında kaydırma (scroll) hissi ve hızı birbirinden ayırt edilemeyecek kadar tutarlı olur.
2. Arkada ağır CPU yükü (ör. derleme) varken bile odaktaki uygulamanın kaydırma/UI tepkisi 144Hz akıcılığını korur.
3. Oyunlarda ve klavye/fare tıklamalarında ölçülebilir (`> 0.1 ms`) ekstra input lag oluşmaz.
