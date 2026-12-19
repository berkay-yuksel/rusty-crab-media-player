-- Rust Medya Oynatici - ozel ekran ustu kontrol paneli (OSC)
-- Lua 5.1 / LuaJIT uyumlu. mpv'nin yerlesik OSC'si kapali; yerine bu calisir.
--
-- Alt cubuk (soldan saga):
--   [menu] [onceki parca] [-10 sn] [oynat/duraklat] [+10 sn] [sonraki parca]
--   gecen sure  ---- arama cubugu ----  kalan sure   [hiz] [altyazi] [ses] [tam ekran]
--
-- Klavye:
--   Yukari / Asagi : ses +5 / -5
--   Sol / Sag      : 10 sn geri / ileri
--   + / -          : hiz +0.25 / -0.25 (0.25x - 4x)
--   > / <  ,  NEXT / PREV (medya tuslari) : sonraki / onceki parca
--
-- Sag tik  : kucuk menu (Compact moda gec / Sabitle / Compact moddan cik)
-- Compact mod (kucuk, cercevesiz, her zaman en ustte pencere):
--   Fare tekeri  : boyutu buyut / kucult (sabitliyken calismaz)
--   Sol tikla surukle : pencereyi tasi (sabitliyken calismaz)
--   Ortadaki dugme    : oynat / duraklat

local SPEEDS = { 2, 1.75, 1.5, 1.25, 1, 0.5 }  -- hiz menusu (yukaridan asagiya)
local SPEED_MIN, SPEED_MAX = 0.25, 4.0        -- hassas ayar / klavye sinirlari
local SPEED_FINE = 0.05                       -- hassas ayar adimi
local SPEED_KEY_STEP = 0.25                   -- + / - tuslarinin adimi
local HIDE_AFTER = 2.0                      -- fare durunca panelin gizlenme suresi (sn)

-- Compact (kucuk / PiP) mod ayarlari
local COMPACT_DEFAULT_W = 420               -- ilk acilistaki genislik (piksel)
local COMPACT_MIN_W = 160                   -- tekerlekle kucultme siniri
local COMPACT_MAX_W = 900                   -- tekerlekle buyutme siniri
local COMPACT_RESIZE_STEP = 1.1             -- her tekerlek adiminda buyume orani

local WHITE  = "&HFFFFFF&"
local ACCENT = "&H2B42CE&"  -- Rust turuncusu (#CE422B), BGR sirali
local GREY   = "&H8C8C8C&"
local BLACK  = "&H000000&"

-- Arayüz dili: Rust tarafı "%APPDATA%\rust-player\lang.txt" dosyasına
-- "tr" ya da "en" yazar; burada açılışta ve saniyede bir okunur.
local LANG_EN = false
local function L(tr, en)
  if LANG_EN then return en end
  return tr
end
local function lang_file_path()
  local appdata = os.getenv("APPDATA")
  if not appdata then return nil end
  return appdata .. "\\rust-player\\lang.txt"
end
local function read_lang()
  local path = lang_file_path()
  if not path then return false end
  local f = io.open(path, "r")
  if not f then return false end
  local v = f:read("*a") or ""
  f:close()
  return v:match("^%s*en") ~= nil
end
LANG_EN = read_lang()

local osd = mp.create_osd_overlay("ass-events")
local last_data = nil

local st = {
  last_move = -100,
  mx = -1, my = -1, hover = false,
  dragging = false,
  speed_menu = false,
  show_total = false,
  regions = {},
  visible = false,
  sub_count = 0,
  cmd_n = 0,
  seek_x1 = nil, seek_x2 = nil,

  -- compact / PiP mod
  compact = false,
  pinned = false,
  pre_scale = nil,             -- compact moda girmeden onceki window-scale (cikista geri yuklenir)
  pre_geometry = nil,          -- compact moda girmeden onceki geometry (cikista geri yuklenir)
  ctx_menu = false,            -- sag tik menusu acik mi
  ctx_x = 0, ctx_y = 0,        -- sag tik menusunun acildigi nokta

  main_menu = false,           -- ust-soldaki (≡) menu acik mi
  vol_popup = false,           -- ses düğmesinin üstündeki ses çubuğu açık mı
  vol_drag = false,            -- ses çubuğu sürükleniyor mu
  vol_y1 = nil, vol_y2 = nil,  -- ses çubuğunun üst/alt ucu (ekran y)
  menu_anchor_x = 0, menu_anchor_y = 0,
}

local render  -- ileri bildirim
local enter_compact, exit_compact, toggle_pin, resize_step, ctx_items, build_ctx_menu  -- ileri bildirim
local main_menu_items, build_main_menu  -- ileri bildirim
local update_window_dragging  -- ileri bildirim

------------------------------------------------------------------
-- Yardimcilar
------------------------------------------------------------------

local function now()
  return mp.get_time()
end

local function fmt_time(sec)
  if not sec or sec < 0 then sec = 0 end
  sec = math.floor(sec)
  local h = math.floor(sec / 3600)
  local m = math.floor((sec % 3600) / 60)
  local s = sec % 60
  if h > 0 then
    return string.format("%d:%02d:%02d", h, m, s)
  end
  return string.format("%d:%02d", m, s)
end

-- Salise (saniyenin yüzde biri) ile: 1:23.45 / 1:02:03.45
local function fmt_time_cs(sec)
  if not sec or sec < 0 then sec = 0 end
  local cs = math.floor(sec * 100 + 0.5)
  local whole = math.floor(cs / 100)
  return string.format("%s.%02d", fmt_time(whole), cs % 100)
end

local function fmt_speed(sp)
  return string.format("%g", sp)
end

local function ass_escape(str)
  str = str:gsub("\\", "\\\239\187\191")
  str = str:gsub("{", "\\{")
  str = str:gsub("[\r\n]+", " ")
  return str
end

local function has_file()
  return mp.get_property("path") ~= nil
end

local function get_speed()
  return mp.get_property_number("speed", 1) or 1
end

-- Videonun kendi (kod cozulmus) piksel boyutu; oran hesaplari icin kullanilir
local function video_wh()
  local dw = mp.get_property_number("dwidth") or mp.get_property_number("width") or 1280
  local dh = mp.get_property_number("dheight") or mp.get_property_number("height")
  if not dw or dw <= 0 then dw = 1280 end
  if not dh or dh <= 0 then dh = math.floor(dw * 9 / 16) end
  return dw, dh
end

local function poke()
  st.last_move = now()
  render()
end

-- Rust uygulamasina komut gonder (sonraki/onceki parca)
-- Rust tarafina komut gonderme: mpv'nin "user-data" ozelligi bazi
-- libmpv surumlerinde host tarafinda guvenilir okunamiyor, bu yuzden asil
-- kanal olarak basit bir dosya kullaniliyor (Rust tarafi bunu her turda okur).
-- user-data yazimi da (calisirsa fayda saglar, calismazsa zararı olmaz) yedek olarak kalıyor.
local function cmd_file_path()
  local appdata = os.getenv("APPDATA")
  if not appdata then return nil end
  return appdata .. "\\rust-player\\cmd.txt"
end

local function send(cmd)
  st.cmd_n = st.cmd_n + 1
  local payload = cmd .. "#" .. st.cmd_n
  local path = cmd_file_path()
  if path then
    local f = io.open(path, "w")
    if f then
      f:write(payload)
      f:close()
    else
      mp.osd_message(L("Rust arayüzüne ulaşılamadı (dosya yazılamadı)", "Could not reach the app (file write failed)"), 2)
    end
  end
  mp.set_property_native("user-data/rmp/cmd", payload)
end

-- Oynat/duraklat. Video bitmiş, son karede bekliyorsa baştan başlatır.
local function play_pause()
  if mp.get_property_bool("eof-reached") then
    mp.commandv("seek", "0", "absolute")
    mp.set_property_bool("pause", false)
  else
    mp.commandv("cycle", "pause")
  end
end

local function set_speed(sp)
  mp.set_property_number("speed", sp)
end

-- Hızı `step` kadar değiştirir ve en yakın `step` katına yuvarlar.
local function step_speed(dir, step)
  step = step or SPEED_KEY_STEP
  local cur = get_speed()
  local target = math.floor((cur + step * dir) / step + 0.5) * step
  target = math.floor(target * 100 + 0.5) / 100          -- kayan nokta tortusunu temizle
  target = math.max(SPEED_MIN, math.min(SPEED_MAX, target))
  set_speed(target)
  mp.osd_message(L("Hız: ", "Speed: ") .. fmt_speed(target) .. "x", 1.5)
  poke()
end

------------------------------------------------------------------
-- Compact (kucuk / PiP) mod
------------------------------------------------------------------

enter_compact = function()
  if st.compact then return end
  st.pre_scale = mp.get_property_number("window-scale") or 1
  st.pre_geometry = mp.get_property("geometry") or ""
  local dw, dh = video_wh()
  local tw = COMPACT_DEFAULT_W
  local th = math.max(90, math.floor(tw * dh / dw))
  mp.set_property_bool("keepaspect", true)
  mp.set_property_bool("border", false)
  mp.set_property_bool("ontop", true)
  -- sag-alt kosede baslat; "-24-24" ekranin sag/alt kenarindan 24px icerde demek
  mp.commandv("set", "geometry", string.format("%dx%d-24-24", tw, th))
  st.compact = true
  st.pinned = false
  st.ctx_menu = false
  st.speed_menu = false
  mp.osd_message(L("Compact mod açık (sağ tıkla çıkabilirsiniz)", "Compact mode on (right-click to exit)"), 2)
  poke()
end

-- Pencere ayarlarını compact öncesine döndürür. geometry de geri alınmalı:
-- mpv çekirdeği video kapatılınca da açık kaldığı için compact'ın
-- "sağ alt köşe, küçük boyut" geometry'si yoksa bir sonraki videoya da uygulanır.
local function restore_window_after_compact()
  mp.set_property("geometry", st.pre_geometry or "")
  mp.set_property_bool("window-dragging", true)
  mp.set_property_bool("border", true)
  mp.set_property_bool("ontop", false)
  mp.set_property_number("window-scale", st.pre_scale or 1)
end

exit_compact = function()
  if not st.compact then return end
  restore_window_after_compact()
  st.compact = false
  st.pinned = false
  st.ctx_menu = false
  mp.osd_message(L("Compact moddan çıkıldı", "Compact mode off"), 1.5)
  poke()
end

toggle_pin = function()
  st.pinned = not st.pinned
  -- sabitken pencere ne surukleyerek tasinabilir ne de tekerlekle boyutlandirilabilir
  mp.set_property_bool("window-dragging", not st.pinned)
  st.ctx_menu = false
  mp.osd_message(st.pinned and L("Sabitlendi", "Pinned") or L("Sabit kaldırıldı", "Unpinned"), 1.5)
  poke()
end

resize_step = function(dir)
  if not st.compact or st.pinned then return end
  local dw = video_wh()
  local cur = mp.get_property_number("osd-width") or COMPACT_DEFAULT_W
  local target = cur * (dir > 0 and COMPACT_RESIZE_STEP or (1 / COMPACT_RESIZE_STEP))
  target = math.max(COMPACT_MIN_W, math.min(COMPACT_MAX_W, target))
  mp.set_property_number("window-scale", target / dw)
  poke()
end

-- Sag tik menusundeki secenekler, mevcut duruma gore degisir
ctx_items = function()
  local items = {}
  if not st.compact then
    items[#items + 1] = { label = L("Compact modu", "Compact mode"), click = enter_compact }
  else
    if st.pinned then
      items[#items + 1] = { label = L("Sabiti kaldır", "Unpin"), click = toggle_pin }
    else
      items[#items + 1] = { label = L("Sabitle", "Pin"), click = toggle_pin }
    end
    items[#items + 1] = { label = L("Compact moddan çık", "Exit compact mode"), click = exit_compact }
  end
  return items
end

------------------------------------------------------------------
-- ASS cizim yardimcilari (her sekil kendi (0,0) noktasindan baslar)
------------------------------------------------------------------

local function rectpts(x, y, w, h)
  return { { x, y }, { x + w, y }, { x + w, y + h }, { x, y + h } }
end

local function shape(x, y, polys, color, alpha)
  local parts = {}
  for _, pts in ipairs(polys) do
    local t = {}
    for i = 1, #pts do
      t[#t + 1] = string.format("%.1f %.1f", pts[i][1], pts[i][2])
    end
    parts[#parts + 1] = "m " .. t[1] .. " l " .. table.concat(t, " ", 2)
  end
  return string.format(
    "{\\an7\\pos(%.1f,%.1f)\\bord0\\shad0\\1c%s\\1a&H%02X&\\p1}%s{\\p0}",
    x, y, color, alpha or 0, table.concat(parts, " "))
end

-- Dolu daire (arama çubuğu göstergesi gibi yuvarlak işaretler için)
local function circle(cx, cy, r, color, alpha)
  local n = 16
  local pts = {}
  for i = 0, n - 1 do
    local t = math.rad(360 * i / n)
    pts[#pts + 1] = { r + r * math.cos(t), r + r * math.sin(t) }
  end
  return shape(cx - r, cy - r, { pts }, color, alpha)
end

local function rect(x, y, w, h, color, alpha)
  return shape(x, y, { rectpts(0, 0, w, h) }, color, alpha)
end

local function text(x, y, an, fs, color, str, clip)
  local tags = string.format("{\\an%d\\pos(%.1f,%.1f)\\fs%.0f\\bord0\\shad0\\q2\\1c%s",
    an, x, y, fs, color)
  if clip then
    tags = tags .. string.format("\\clip(%.0f,%.0f,%.0f,%.0f)", clip[1], clip[2], clip[3], clip[4])
  end
  return tags .. "}" .. str
end

local icons = {}

function icons.play(cx, cy, u, c, alpha)
  local w = u * 0.9
  return shape(cx - w / 2, cy - u / 2, { { { 0, 0 }, { w, u / 2 }, { 0, u } } }, c, alpha)
end

function icons.pause(cx, cy, u, c, alpha)
  local w = u * 0.9
  local b = u * 0.3
  return shape(cx - w / 2, cy - u / 2, { rectpts(0, 0, b, u), rectpts(w - b, 0, b, u) }, c, alpha)
end

function icons.prev(cx, cy, u, c)
  local w = u * 0.9
  local b = u * 0.16
  return shape(cx - w / 2, cy - u / 2,
    { rectpts(0, 0, b, u), { { w, 0 }, { b + u * 0.06, u / 2 }, { w, u } } }, c)
end

function icons.next(cx, cy, u, c)
  local w = u * 0.9
  local b = u * 0.16
  return shape(cx - w / 2, cy - u / 2,
    { { { 0, 0 }, { w - b - u * 0.06, u / 2 }, { 0, u } }, rectpts(w - b, 0, b, u) }, c)
end

-- Lua 5.1/LuaJIT'te math.atan2 var, 5.3+'ta math.atan(y,x) oldu; ikisini de destekle
local atan2 = math.atan2 or function(y, x) return math.atan(y, x) end

-- iPhone tarzi "10 sn ileri/geri" ikonu: acik bir daire + ok ucu + ortada sayi.
-- forward=false iken ayna alinir (geri sarma oku).
function icons.seek(cx, cy, r, forward, c, number)
  local n = 28
  local gap = 64                    -- daireden eksik birakilan aci (asagida ortali)
  local a0, a1 = 90 + gap / 2, 90 - gap / 2 + 360
  local thick = r * 0.22
  local r_out, r_in = r, r - thick

  local function pt(rad_r, t)
    local rad = math.rad(t)
    local x, y = rad_r * math.cos(rad), rad_r * math.sin(rad)
    if not forward then x = -x end
    return { x, y }
  end

  local ring = {}
  for i = 0, n do
    ring[#ring + 1] = pt(r_out, a0 + (a1 - a0) * i / n)
  end
  for i = n, 0, -1 do
    ring[#ring + 1] = pt(r_in, a0 + (a1 - a0) * i / n)
  end
  local ev = { shape(cx, cy, { ring }, c) }

  -- ok ucu: halkanin orta yaricapinda, bitis tegeti yonunde
  local r_mid = (r_out + r_in) / 2
  local step = (a1 - a0) / n
  local pe, pp = pt(r_mid, a1), pt(r_mid, a1 - step)
  local ang = atan2(pe[2] - pp[2], pe[1] - pp[1])
  local ah, spread = r * 0.5, 0.42
  local tip = { pe[1] + ah * 0.55 * math.cos(ang), pe[2] + ah * 0.55 * math.sin(ang) }
  local left = { pe[1] - ah * math.cos(ang - spread), pe[2] - ah * math.sin(ang - spread) }
  local right = { pe[1] - ah * math.cos(ang + spread), pe[2] - ah * math.sin(ang + spread) }
  ev[#ev + 1] = shape(cx, cy, { { tip, left, right } }, c)

  if number then
    ev[#ev + 1] = "{\\b1}" .. text(cx, cy, 5, r * 0.95, c, number)
  end
  return table.concat(ev, "\n")
end

function icons.menu(cx, cy, u, c)
  local t = u * 0.16
  return shape(cx - u / 2, cy - u / 2,
    { rectpts(0, 0, u, t), rectpts(0, u * 0.42, u, t), rectpts(0, u * 0.84, u, t) }, c)
end

function icons.volume(cx, cy, u, c)
  local w = u * 0.7
  return shape(cx - w / 2, cy - u / 2,
    { { { 0, u * 0.3 }, { w * 0.4, u * 0.3 }, { w * 0.4, u * 0.7 }, { 0, u * 0.7 } },
      { { w * 0.4, u * 0.3 }, { w, 0 }, { w, u }, { w * 0.4, u * 0.7 } } }, c)
end

-- Sessiz: hoparlörün üstünde çapraz çizgi
function icons.volume_muted(cx, cy, u, c)
  local half = u * 0.55
  local d = (u * 0.13) / (2 * math.sqrt(2))   -- çizgi kalınlığının yarısı, 45°'ye dik
  local slash = shape(0, 0, { {
    { cx - half + d, cy - half - d }, { cx + half + d, cy + half - d },
    { cx + half - d, cy + half + d }, { cx - half - d, cy - half + d },
  } }, c)
  return icons.volume(cx, cy, u, c) .. "\n" .. slash
end

function icons.fullscreen(cx, cy, u, c)
  local a = u * 0.38
  local t = u * 0.14
  return shape(cx - u / 2, cy - u / 2, {
    { { 0, 0 }, { a, 0 }, { a, t }, { t, t }, { t, a }, { 0, a } },
    { { u - a, 0 }, { u, 0 }, { u, a }, { u - t, a }, { u - t, t }, { u - a, t } },
    { { 0, u - a }, { t, u - a }, { t, u - t }, { a, u - t }, { a, u }, { 0, u } },
    { { u, u - a }, { u, u }, { u - a, u }, { u - a, u - t }, { u - t, u - t }, { u - t, u - a } },
  }, c)
end

------------------------------------------------------------------
-- Yerlesim
------------------------------------------------------------------

-- Panel ölçeği ve düzeni.
-- Yatay pencere: tek satır (solda menü + oynatma düğmeleri, ortada arama
-- çubuğu, sağda hız/CC/ses/tam ekran).
-- Dikey (ya da çok dar) pencere: iki satır. Üstte süreler + arama çubuğu,
-- altta solda menü + hız, ortada beşli, sağda ses + tam ekran. Ölçek
-- genişliğe de baktığı için düğmeler küçülür ve birbirine girmez.
local function metrics(w, h)
  if w >= h then
    -- yatay: eskisiyle birebir aynı ölçek ve tek satır
    local s = math.max(0.75, math.min(2.5, h / 720))
    if (w / s) >= 760 then
      return s, 96 * s, false
    end
  end
  -- dikey, ya da tek satırın sığmayacağı kadar küçük pencere
  local s = math.max(0.55, math.min(2.5, math.min(h / 720, w / 580)))
  return s, 128 * s, true
end

local function hit(r, x, y)
  return x >= r.x1 and x <= r.x2 and y >= r.y1 and y <= r.y2
end

-- ≡ düğmesi bu popup'ı açar: görüntü oranı (siyah bar) ve altyazı ayarları.
local function loop_on()
  local v = mp.get_property("loop-file")
  return v ~= nil and v ~= "no" and v ~= "0"
end

-- Görüntü sığdırma durumu: "orig" (orijinal oran, gerekirse siyah bar),
-- "crop" (kırparak doldur), "stretch" (uzatarak doldur).
local function fit_mode()
  if mp.get_property_bool("keepaspect") == false then return "stretch" end
  if (mp.get_property_number("panscan") or 0) > 0.99 then return "crop" end
  return "orig"
end

local function set_fit(mode)
  -- önce her şeyi varsayılana döndür (orijinal boyut)
  mp.set_property_number("panscan", 0)
  mp.set_property_number("video-zoom", 0)
  mp.set_property_number("video-pan-x", 0)
  mp.set_property_number("video-pan-y", 0)
  mp.set_property("video-aspect-override", "no")
  mp.set_property("video-unscaled", "no")
  mp.set_property_bool("keepaspect", true)
  if mode == "crop" then
    mp.set_property_number("panscan", 1)
    mp.osd_message(L("Görüntü: kırparak doldur", "Picture: crop to fill"), 1.2)
  elseif mode == "stretch" then
    mp.set_property_bool("keepaspect", false)
    mp.osd_message(L("Görüntü: uzatarak doldur", "Picture: stretch to fill"), 1.2)
  else
    mp.osd_message(L("Görüntü: orijinal boyut", "Picture: original size"), 1.2)
  end
end

main_menu_items = function()
  local function fit_item(mode, tr, en, sep)
    return {
      label = L(tr, en),
      radio = function() return fit_mode() == mode end,
      sep_after = sep,
      click = function() set_fit(mode) end,   -- menü açık kalır, seçim görünsün
    }
  end
  return {
    {
      label = L("Videoyu döngüye al", "Loop video"),
      switch = loop_on,                 -- açma-kapama anahtarı olarak çizilir
      sep_after = true,
      click = function()
        -- menü açık kalır ki anahtarın değiştiği görülsün
        local on = not loop_on()
        mp.set_property("loop-file", on and "inf" or "no")
        mp.osd_message(on and L("Döngü: açık", "Loop: on") or L("Döngü: kapalı", "Loop: off"), 1.2)
      end,
    },
    { header = true, label = L("GÖRÜNTÜ SIĞDIRMA", "PICTURE FIT") },
    fit_item("orig", "Orijinal boyut", "Original size"),
    fit_item("crop", "Kırparak doldur (bar yok)", "Crop to fill (no bars)"),
    fit_item("stretch", "Uzatarak doldur", "Stretch to fill", true),
    {
      label = L("Altyazı bul (çevrimiçi)…", "Find subtitles (online)…"),
      click = function()
        send("find_subtitles")
        st.main_menu = false
      end,
    },
    {
      label = L("Ayarlar…", "Settings…"),
      click = function()
        send("show_settings")
        st.main_menu = false
      end,
    },
  }
end

build_main_menu = function(w, h, ev, regions)
  local s = select(1, metrics(w, h))
  local item_h = 34 * s
  local head_h = 26 * s
  local mw = 260 * s
  local items = main_menu_items()
  local mh = 0
  for _, it in ipairs(items) do
    mh = mh + (it.header and head_h or item_h)
  end

  local mx1 = math.max(6, math.min(w - mw - 6, st.menu_anchor_x))
  local my1 = math.max(6, math.min(h - mh - 6, st.menu_anchor_y - mh))

  ev[#ev + 1] = rect(mx1, my1, mw, mh, BLACK, 0x18)
  local y = my1
  for _, it in ipairs(items) do
    local ih = it.header and head_h or item_h
    local ir = {
      x1 = mx1, x2 = mx1 + mw, y1 = y, y2 = y + ih,
      is_main_menu_item = true,
    }
    if it.header then
      ir.click = function() end     -- tıklanamaz; menü de kapanmasın
      ir.noop = true
    else
      ir.click = function() it.click() end
    end
    regions[#regions + 1] = ir
    ir.hover = (not it.header) and st.hover and hit(ir, st.mx, st.my) or false
    local cy = y + ih / 2
    if it.header then
      -- tıklanamaz grup başlığı
      ev[#ev + 1] = text(mx1 + 16 * s, cy + 2 * s, 4, 13 * s, GREY, it.label)
    else
      if ir.hover then
        ev[#ev + 1] = rect(ir.x1, ir.y1, mw, ih, GREY, 0x80)
      end
      local tx = mx1 + 16 * s
      if it.radio then
        -- seçim noktası: halka, seçiliyse içi turuncu dolu
        local on = it.radio()
        local rr = 7 * s
        local rcx = mx1 + 16 * s + rr
        ev[#ev + 1] = circle(rcx, cy, rr, on and ACCENT or GREY, on and 0 or 0x20)
        ev[#ev + 1] = circle(rcx, cy, rr - 2 * s, BLACK, on and 0x60 or 0x10)
        if on then
          ev[#ev + 1] = circle(rcx, cy, rr - 3.5 * s, ACCENT)
        end
        tx = rcx + rr + 10 * s
      end
      ev[#ev + 1] = text(tx, cy, 4, 18 * s,
        (ir.hover or (it.radio and it.radio())) and ACCENT or WHITE, it.label)
    end
    if it.switch then
      -- açma-kapama anahtarı: açıkken turuncu, topuz sağda
      local on = it.switch()
      local sw, sh = 36 * s, 18 * s
      local sx = mx1 + mw - 16 * s - sw
      local scy = cy
      local rr = sh / 2
      local fill = on and ACCENT or GREY
      local a = on and 0 or 0x40
      -- tek parça hap şekli (yarı saydam parçalar üst üste binip koyulaşmasın)
      local pts = {}
      for k = 0, 12 do                                   -- sağ yarım daire
        local t = math.rad(-90 + 180 * k / 12)
        pts[#pts + 1] = { sw - rr + rr * math.cos(t), rr + rr * math.sin(t) }
      end
      for k = 0, 12 do                                   -- sol yarım daire
        local t = math.rad(90 + 180 * k / 12)
        pts[#pts + 1] = { rr + rr * math.cos(t), rr + rr * math.sin(t) }
      end
      ev[#ev + 1] = shape(sx, scy - rr, { pts }, fill, a)
      ev[#ev + 1] = circle(on and (sx + sw - rr) or (sx + rr), scy, rr - 3 * s, WHITE)
    end
    y = y + ih
    if it.sep_after then
      ev[#ev + 1] = rect(mx1 + 10 * s, y - 0.5 * s, mw - 20 * s, 1 * s, GREY, 0x60)
    end
  end
end

local function build_normal(w, h)
  local s, bar_h, two_row = metrics(w, h)
  local units = w / s                       -- ölçeksiz genişlik (yer hesabı için)
  local y0 = h - bar_h
  local title_h = (two_row and 30 or 32) * s
  local seek_h = two_row and 38 * s or 0    -- dikeyde süreler + arama çubuğu satırı
  local row_h = bar_h - title_h - seek_h    -- düğme satırı
  local cy = y0 + title_h + seek_h + row_h / 2
  local scy = two_row and (y0 + title_h + seek_h / 2) or cy
  local u = 22 * s
  local pad = 16 * s
  local bw = 46 * s
  local mx, my = st.mx, st.my

  local ev = {}
  local regions = {}

  local function add_region(r)
    regions[#regions + 1] = r
    r.hover = st.hover and hit(r, mx, my) or false
    return r
  end

  local function col(r)
    return r.hover and ACCENT or WHITE
  end

  -- arka plan
  ev[#ev + 1] = rect(0, y0, w, bar_h, BLACK, 0x55)

  -- baslik
  local title = ass_escape(mp.get_property("media-title") or "")
  ev[#ev + 1] = text(pad, y0 + title_h / 2, 4, 18 * s, WHITE, title,
    { pad, y0, w - pad, y0 + title_h })

  local function region(x, width, click)
    return add_region({
      x1 = x, x2 = x + width, y1 = cy - row_h / 2, y2 = cy + row_h / 2, click = click,
    })
  end

  -- ---------- her iki düzende ortak düğme çizimleri ----------
  local menu_anchor_x, menu_anchor_y = pad, y0 - 8 * s
  local function menu_button(x)
    local r = region(x, bw, function()
      st.main_menu = not st.main_menu
      st.menu_anchor_x, st.menu_anchor_y = menu_anchor_x, menu_anchor_y
      st.ctx_menu = false
      st.speed_menu = false
    end)
    ev[#ev + 1] = icons.menu(x + bw / 2, cy, u * 0.9, col(r))
  end

  local speed = get_speed()
  local speed_w = 72 * s
  local speed_r
  local function speed_button(x)
    speed_r = region(x, speed_w, function() st.speed_menu = not st.speed_menu end)
    speed_r.is_speed_btn = true
    local scol = (speed_r.hover or st.speed_menu or math.abs(speed - 1) > 0.01) and ACCENT or WHITE
    ev[#ev + 1] = text(x + speed_w / 2, cy, 5, 21 * s, scol, fmt_speed(speed) .. "x")
  end

  -- önceki, -10, oynat/duraklat, +10, sonraki; x'ten başlar, bitiş x'ini döndürür
  local play_w = bw * 1.15
  local five_w = bw * 4 + play_w
  local function five_buttons(x)
    local r
    r = region(x, bw, function() send("prev") end)
    ev[#ev + 1] = icons.prev(x + bw / 2, cy, u, col(r))
    x = x + bw
    r = region(x, bw, function() mp.commandv("seek", "-10") end)
    ev[#ev + 1] = icons.seek(x + bw / 2, cy, u * 0.62, false, col(r), "10")
    x = x + bw
    r = region(x, play_w, play_pause)
    if mp.get_property_bool("pause") then
      ev[#ev + 1] = icons.play(x + play_w / 2, cy, u * 1.15, col(r))
    else
      ev[#ev + 1] = icons.pause(x + play_w / 2, cy, u * 1.15, col(r))
    end
    x = x + play_w
    r = region(x, bw, function() mp.commandv("seek", "10") end)
    ev[#ev + 1] = icons.seek(x + bw / 2, cy, u * 0.62, true, col(r), "10")
    x = x + bw
    r = region(x, bw, function() send("next") end)
    ev[#ev + 1] = icons.next(x + bw / 2, cy, u, col(r))
    return x + bw
  end

  -- sağ kenardan: tam ekran + ses; kalan sağ x'i döndürür
  -- sağ kenardan: tam ekran + ses; kalan sağ x'i döndürür.
  -- vertical: dikey düzen (ses düğmesi hız düğmesiyle aynı genişlikte, yazısız;
  -- böylece ses-tam ekran aralığı ≡-hız aralığına eşit olur)
  local function volume_and_fullscreen(rx, vertical)
    local r = region(rx - bw, bw, function() mp.commandv("cycle", "fullscreen") end)
    ev[#ev + 1] = icons.fullscreen(rx - bw / 2, cy, u * 0.9, col(r))
    rx = rx - bw
    local vol = mp.get_property_number("volume", 100) or 100
    local muted = mp.get_property_bool("mute")
    local vol_w = vertical and speed_w or 88 * s
    local x1 = rx - vol_w
    local vr = region(x1, vol_w, function() mp.commandv("cycle", "mute") end)
    local icon_x = vertical and (x1 + vol_w / 2) or (x1 + 22 * s)
    if muted then
      ev[#ev + 1] = icons.volume_muted(icon_x, cy, u, col(vr))
    else
      ev[#ev + 1] = icons.volume(icon_x, cy, u, col(vr))
    end
    if not vertical then
      ev[#ev + 1] = text(x1 + 40 * s, cy, 4, 18 * s, muted and GREY or col(vr),
        string.format("%d", math.floor(vol + 0.5)))
    end

    -- ---------- ses çubuğu (düğmenin üstüne gelince açılır) ----------
    local pw, ph = 40 * s, 132 * s
    local px1 = math.max(4 * s, math.min(w - pw - 4 * s, icon_x - pw / 2))
    local py2 = y0 - 4 * s
    local py1 = py2 - ph
    -- düğmeden çubuğa giderken açık kalsın diye aradaki boşluğu da kapsayan alan
    local zone = {
      x1 = math.min(px1, x1), x2 = math.max(px1 + pw, x1 + vol_w),
      y1 = py1, y2 = cy + row_h / 2,
    }
    local show = vr.hover or st.vol_drag or (st.vol_popup and st.hover and hit(zone, mx, my))
    st.vol_popup = show and true or false
    if show then
      ev[#ev + 1] = rect(px1, py1, pw, ph, BLACK, 0x28)
      local tx = px1 + pw / 2
      local t_top, t_bot = py1 + 30 * s, py2 - 14 * s
      local len = t_bot - t_top
      local frac = muted and 0 or math.max(0, math.min(1, vol / 100))
      local th = 5 * s
      ev[#ev + 1] = rect(tx - th / 2, t_top, th, len, GREY, 0x50)
      ev[#ev + 1] = rect(tx - th / 2, t_bot - len * frac, th, len * frac, ACCENT)
      ev[#ev + 1] = circle(tx, t_bot - len * frac, 7 * s, WHITE)
      ev[#ev + 1] = text(tx, py1 + 15 * s, 5, 16 * s, muted and GREY or WHITE,
        string.format("%d", math.floor(vol + 0.5)))
      local sr = add_region({ x1 = px1, x2 = px1 + pw, y1 = py1, y2 = py2, drag = true })
      sr.vol = true
      st.vol_y1, st.vol_y2 = t_top, t_bot
    end
    return x1
  end

  local tl, tr_x   -- süre yazılarının sol ve sağ sınırı
  if two_row then
    -- ---------- dikey: sol menü + hız | ortada beşli | sağ ses + tam ekran ----------
    menu_button(pad)
    speed_button(pad + bw)
    five_buttons(w / 2 - five_w / 2)
    volume_and_fullscreen(w - pad, true)
    tl, tr_x = pad, w - pad
  else
    -- ---------- yatay: menü + beşli solda, hız/CC/ses/tam ekran sağda ----------
    menu_button(pad)
    local bx = five_buttons(pad + bw)
    local rx = volume_and_fullscreen(w - pad, false)
    if units >= 900 then
      local sid = mp.get_property_number("sid")
      local cc_w = 84 * s
      rx = rx - cc_w
      local r = region(rx, cc_w, function() mp.commandv("osd-auto", "cycle", "sub") end)
      local label = "CC " .. (sid and string.format("%d", sid) or "-") .. "/" .. st.sub_count
      ev[#ev + 1] = text(rx + cc_w / 2, cy, 5, 18 * s, col(r), label)
    end
    rx = rx - speed_w
    speed_button(rx)
    tl, tr_x = bx, rx
  end

  -- ---------- süreler + arama çubuğu ----------
  local tw = 92 * s
  local pos = mp.get_property_number("time-pos") or 0
  local dur = mp.get_property_number("duration")
  -- Sürüklerken çubuk ve süre farenin olduğu yeri gösterir, videonun o an
  -- bulunduğu kareyi değil: yoksa arama sürerken topuz ileri geri titrer.
  local dragging = st.dragging and st.drag_frac and dur and dur > 0
  local shown_pos = dragging and (st.drag_frac * dur) or pos
  -- Bırakınca son arama bitene kadar (en fazla 1 sn) hedefte kalsın; yoksa
  -- topuz bir anlık eski yerine dönüp geri gelir.
  if not dragging and st.seek_target then
    if now() - st.seek_target_t < 1 and math.abs(pos - st.seek_target) > 0.25 then
      shown_pos = st.seek_target
    else
      st.seek_target = nil
    end
  end

  local left_label = fmt_time(shown_pos)
  if dragging and shown_pos < 3600 then
    left_label = fmt_time_cs(shown_pos)       -- sürüklerken salise de görünsün
  end
  ev[#ev + 1] = text(tl + tw / 2, scy, 5, 20 * s, WHITE, left_label)
  local sx1 = tl + tw + 6 * s

  local right_label
  if dur then
    if st.show_total then
      right_label = fmt_time(dur)
    else
      right_label = "-" .. fmt_time(math.max(0, (dur - shown_pos) / math.max(speed, 0.01)))
    end
  else
    right_label = "--:--"
  end
  local time_h = two_row and seek_h or row_h
  local tr = add_region({
    x1 = tr_x - tw, x2 = tr_x, y1 = scy - time_h / 2, y2 = scy + time_h / 2,
    click = function() st.show_total = not st.show_total end,
  })
  ev[#ev + 1] = text(tr_x - tw / 2, scy, 5, 20 * s, col(tr), right_label)
  local sx2 = tr_x - tw - 6 * s

  st.seek_x1, st.seek_x2 = nil, nil
  if sx2 - sx1 > 40 * s then
    local bar = add_region({
      x1 = sx1, x2 = sx2, y1 = scy - 18 * s, y2 = scy + 18 * s, drag = true,
    })
    local th = 6 * s
    local len = sx2 - sx1
    local frac = 0
    if dur and dur > 0 then
      frac = math.max(0, math.min(1, shown_pos / dur))
    end
    ev[#ev + 1] = rect(sx1, scy - th / 2, len, th, GREY, 0x50)
    ev[#ev + 1] = rect(sx1, scy - th / 2, len * frac, th, bar.hover and ACCENT or WHITE)
    local kr = 7 * s
    ev[#ev + 1] = circle(sx1 + len * frac, scy, kr, WHITE)
    st.seek_x1, st.seek_x2 = sx1, sx2

    -- fare üstündeyken ya da sürüklerken süre balonu (salise ile)
    if (bar.hover or dragging) and dur and dur > 0 then
      local f = dragging and st.drag_frac or math.max(0, math.min(1, (mx - sx1) / len))
      local label = fmt_time_cs(f * dur)
      local bw = (#label * 10 + 16) * s
      local tx = math.max(bw / 2, math.min(w - bw / 2, sx1 + len * f))
      ev[#ev + 1] = rect(tx - bw / 2, y0 - 34 * s, bw, 28 * s, BLACK, 0x30)
      ev[#ev + 1] = text(tx, y0 - 20 * s, 5, 18 * s, WHITE, label)
    end
  end

  -- ---------- hız menüsü (hazır hızlar + hassas ayar) ----------
  st.speed_menu_rect = nil
  if st.speed_menu then
    local item_h = 28 * s
    local fine_h = 30 * s
    local mw = 112 * s
    local mh = item_h * #SPEEDS + fine_h
    local center = (speed_r.x1 + speed_r.x2) / 2
    local mx1 = math.max(4 * s, math.min(w - mw - 4 * s, center - mw / 2))
    local my1 = y0 - mh - 8 * s
    st.speed_menu_rect = { x1 = mx1, x2 = mx1 + mw, y1 = my1, y2 = my1 + mh }
    ev[#ev + 1] = rect(mx1, my1, mw, mh, BLACK, 0x28)
    for i, sp in ipairs(SPEEDS) do
      local ir = add_region({
        x1 = mx1, x2 = mx1 + mw, y1 = my1 + (i - 1) * item_h, y2 = my1 + i * item_h,
        click = function()
          set_speed(sp)
          st.speed_menu = false
        end,
      })
      ir.is_speed_item = true
      if ir.hover then
        ev[#ev + 1] = rect(ir.x1, ir.y1, mw, item_h, GREY, 0x80)
      end
      local active = math.abs(sp - speed) < 0.001
      ev[#ev + 1] = text(mx1 + mw / 2, my1 + (i - 0.5) * item_h, 5, 18 * s,
        (active or ir.hover) and ACCENT or WHITE, fmt_speed(sp) .. "x")
    end

    -- hassas ayar: [ − ]  1.05x  [ + ]  (tekerlek de çalışır)
    local hy = my1 + item_h * #SPEEDS
    ev[#ev + 1] = rect(mx1 + 10 * s, hy, mw - 20 * s, 1 * s, GREY, 0x60)
    local fy = hy
    local fcy = fy + fine_h / 2
    local bw2 = 30 * s
    local function fine_btn(x, dir, glyph)
      local r = add_region({
        x1 = x, x2 = x + bw2, y1 = fy, y2 = fy + fine_h,
        click = function() step_speed(dir, SPEED_FINE) end,
      })
      r.is_speed_item = true
      if r.hover then
        ev[#ev + 1] = rect(r.x1, r.y1, bw2, fine_h, GREY, 0x80)
      end
      local c = r.hover and ACCENT or WHITE
      local half, th = 6 * s, 1.25 * s
      ev[#ev + 1] = rect(x + bw2 / 2 - half, fcy - th, half * 2, th * 2, c)
      if glyph == "+" then
        ev[#ev + 1] = rect(x + bw2 / 2 - th, fcy - half, th * 2, half * 2, c)
      end
    end
    fine_btn(mx1, -1, "-")
    fine_btn(mx1 + mw - bw2, 1, "+")
    local mid = add_region({ x1 = mx1 + bw2, x2 = mx1 + mw - bw2, y1 = fy, y2 = fy + fine_h,
      click = function() end, noop = true })
    mid.is_speed_item = true
    local is_preset = false
    for _, sp in ipairs(SPEEDS) do
      if math.abs(sp - speed) < 0.001 then is_preset = true end
    end
    ev[#ev + 1] = text(mx1 + mw / 2, fcy, 5, 17 * s,
      is_preset and WHITE or ACCENT, fmt_speed(speed) .. "x")
  end

  return ev, regions
end

------------------------------------------------------------------
-- Compact (kucuk) panel: sadece ortada oynat/duraklat dugmesi
------------------------------------------------------------------

local function build_compact(w, h)
  local ev, regions = {}, {}
  local mx, my = st.mx, st.my

  local function add_region(r)
    regions[#regions + 1] = r
    r.hover = st.hover and hit(r, mx, my) or false
    return r
  end

  local scale = math.max(0.6, math.min(2.2, math.min(w, h) / 320))
  local rad = 42 * scale
  local cx, cy = w / 2, h / 2

  local btn = add_region({
    x1 = cx - rad, x2 = cx + rad, y1 = cy - rad, y2 = cy + rad,
    click = play_pause,
  })

  -- arka planda geometrik şekil yok; okunabilirlik için ikonun arkasına
  -- hafif bir gölge kopyası çiziliyor, sonra gerçek renkli ikon üstüne
  local icon_col = btn.hover and ACCENT or WHITE
  local shadow = "&H000000&"
  local shadow_off = 2 * scale
  if mp.get_property_bool("pause") then
    ev[#ev + 1] = icons.play(cx + shadow_off, cy + shadow_off, rad * 1.05, shadow, 0x60)
    ev[#ev + 1] = icons.play(cx, cy, rad * 1.05, icon_col)
  else
    ev[#ev + 1] = icons.pause(cx + shadow_off, cy + shadow_off, rad * 1.05, shadow, 0x60)
    ev[#ev + 1] = icons.pause(cx, cy, rad * 1.05, icon_col)
  end

  if st.pinned then
    -- ufak bir "sabit" isareti, ust-sol kosede
    local px, py = 14 * scale, 14 * scale
    ev[#ev + 1] = rect(px, py, 10 * scale, 10 * scale, ACCENT, 0x30)
  end

  return ev, regions
end

build_ctx_menu = function(w, h, ev, regions)
  local s = select(1, metrics(w, h))
  local item_h = 34 * s
  local mw = 190 * s
  local items = ctx_items()
  local mh = item_h * #items
  local mx1 = math.max(6, math.min(w - mw - 6, st.ctx_x))
  local my1 = math.max(6, math.min(h - mh - 6, st.ctx_y))

  ev[#ev + 1] = rect(mx1, my1, mw, mh, BLACK, 0x18)
  for i, it in ipairs(items) do
    local ir = {
      x1 = mx1, x2 = mx1 + mw, y1 = my1 + (i - 1) * item_h, y2 = my1 + i * item_h,
      is_ctx_item = true,
      click = function() it.click() end,
    }
    regions[#regions + 1] = ir
    ir.hover = st.hover and hit(ir, st.mx, st.my) or false
    if ir.hover then
      ev[#ev + 1] = rect(ir.x1, ir.y1, mw, item_h, GREY, 0x80)
    end
    ev[#ev + 1] = text(mx1 + 16 * s, my1 + (i - 0.5) * item_h, 4, 18 * s,
      ir.hover and ACCENT or WHITE, it.label)
  end
end

local function build(w, h)
  local ev, regions
  if st.compact then
    ev, regions = build_compact(w, h)
  else
    ev, regions = build_normal(w, h)
  end
  if st.ctx_menu then
    build_ctx_menu(w, h, ev, regions)
  end
  if st.main_menu and not st.compact then
    build_main_menu(w, h, ev, regions)
  end
  return table.concat(ev, "\n"), regions
end

------------------------------------------------------------------
-- Cizim / gorunurluk
------------------------------------------------------------------

local function hide()
  if update_window_dragging then update_window_dragging(false) end
  if st.visible or last_data ~= nil then
    osd.data = ""
    osd:remove()
  end
  st.visible = false
  st.regions = {}
  last_data = nil
end

render = function()
  local w = mp.get_property_number("osd-width", 0) or 0
  local h = mp.get_property_number("osd-height", 0) or 0
  if w <= 0 or h <= 0 or not has_file() then
    st.speed_menu = false
    st.ctx_menu = false
    st.main_menu = false
    st.dragging = false
    st.vol_drag = false
    st.vol_popup = false
    return hide()
  end

  local show
  if st.compact then
    -- compact modda alt cubuk yok; sadece ortadaki dugme (fare uzerindeyken,
    -- duraklatilmisken ya da sag tik menusu acikken) gorunur
    show = st.ctx_menu
      or mp.get_property_bool("pause")
      or (now() - st.last_move) < HIDE_AFTER
  else
    local _, bar_h = metrics(w, h)
    local in_bar = st.hover and st.my >= h - bar_h
    show = st.dragging or st.vol_drag or st.speed_menu or st.ctx_menu or st.main_menu
      or (st.vol_popup and st.hover) or in_bar
      or mp.get_property_bool("pause")
      or (now() - st.last_move) < HIDE_AFTER
  end
  if not show then
    return hide()
  end

  local data, regions = build(w, h)
  st.regions = regions
  st.visible = true
  if data ~= last_data or osd.res_x ~= w or osd.res_y ~= h then
    osd.res_x = w
    osd.res_y = h
    osd.data = data
    osd:update()
    last_data = data
  end
  if update_window_dragging then update_window_dragging(true) end
end

------------------------------------------------------------------
-- Fare
------------------------------------------------------------------

local function seek_to_mouse(final)
  if not st.seek_x1 then return end
  local dur = mp.get_property_number("duration")
  if not dur or dur <= 0 then return end
  local f = (st.mx - st.seek_x1) / (st.seek_x2 - st.seek_x1)
  f = math.max(0, math.min(1, f))
  st.drag_frac = f
  -- Sürüklerken de tam kareye ara. "keyframes" hızlıdır ama anahtar kareler
  -- seyrek olan videolarda (telefon / Reels gibi dikey videolar çoğu zaman
  -- öyle) birkaç saniyelik basamaklarla zıplar; mpv art arda gelen aramaları
  -- zaten birleştirdiği için tam arama akıcı kalır.
  mp.commandv("seek", string.format("%.3f", f * dur), "absolute+exact")
  if final then
    st.drag_frac = nil
    st.seek_target = f * dur
    st.seek_target_t = now()
  end
end

local function set_volume_from_mouse()
  if not st.vol_y1 then return end
  local f = (st.vol_y2 - st.my) / (st.vol_y2 - st.vol_y1)
  f = math.max(0, math.min(1, f))
  mp.set_property_number("volume", math.floor(f * 100 + 0.5))
  if mp.get_property_bool("mute") then
    mp.set_property_bool("mute", false)
  end
end

local function region_at(x, y)
  for i = #st.regions, 1, -1 do
    local r = st.regions[i]
    if (r.click or r.drag) and hit(r, x, y) then
      return r
    end
  end
  return nil
end

-- mpv, videonun üstünde sol tuş basılıyken fare oynayınca pencereyi sürükler;
-- betiğin tıklamayı yakalaması bunu engellemiyor. Ses çubuğunu ya da arama
-- çubuğunu sürüklerken pencere de kayıyor ve çubuk takılıyordu. Fare panelin,
-- bir düğmenin ya da ses çubuğunun üstündeyken sürüklemeyi kapatıyoruz.
local wd_current = nil
update_window_dragging = function(panel_visible)
  local want = true
  if st.compact and st.pinned then
    want = false                                -- sabitlenmiş küçük pencere
  elseif st.dragging or st.vol_drag then
    want = false                                -- çubuk sürükleniyor
  elseif panel_visible and st.hover then
    if region_at(st.mx, st.my) or st.vol_popup then
      want = false                              -- düğme / menü / ses çubuğu üstü
    elseif not st.compact then
      local w = mp.get_property_number("osd-width", 0) or 0
      local h = mp.get_property_number("osd-height", 0) or 0
      local _, bar_h = metrics(w, h)
      if st.my >= h - bar_h then
        want = false                            -- panelin boş yeri
      end
    end
  end
  if want ~= wd_current then
    wd_current = want
    mp.set_property_bool("window-dragging", want)
  end
end

mp.observe_property("mouse-pos", "native", function(_, v)
  if type(v) == "table" then
    st.mx = v.x or -1
    st.my = v.y or -1
    st.hover = v.hover and true or false
    if st.hover then st.last_move = now() end
    if st.dragging then seek_to_mouse(false) end
    if st.vol_drag then set_volume_from_mouse() end
  end
  render()
end)

mp.add_forced_key_binding("MBTN_LEFT", "rmp-click", function(e)
  if e.event == "down" then
    if not st.visible then return end
    local r = region_at(st.mx, st.my)
    local popup_open = st.speed_menu or st.ctx_menu or st.main_menu
    local inside_popup = r and (r.is_speed_item or r.is_speed_btn or r.is_ctx_item or r.is_main_menu_item)
    if popup_open and not inside_popup then
      st.speed_menu = false
      st.ctx_menu = false
      st.main_menu = false
      render()
      return
    end
    if r then
      if r.vol then
        st.vol_drag = true
        set_volume_from_mouse()
      elseif r.drag then
        st.dragging = true
        seek_to_mouse(false)
      elseif r.click then
        r.click()
      end
    end
    render()
  elseif e.event == "up" then
    st.vol_drag = false
    if st.dragging then
      st.dragging = false
      seek_to_mouse(true)
    end
    render()
  end
end, { complex = true })

-- Çift tıklama: videonun üstündeyse tam ekran (mpv'nin alışılmış davranışı),
-- panelin ya da bir düğmenin üstündeyse hiçbir şey. Yoksa +10'a hızlıca iki
-- kez basınca pencere istemeden tam ekrana geçiyordu.
mp.add_forced_key_binding("MBTN_LEFT_DBL", "rmp-dblclick", function()
  if st.visible then
    if st.speed_menu or st.main_menu or st.ctx_menu or region_at(st.mx, st.my) then
      return
    end
    if not st.compact then
      local w = mp.get_property_number("osd-width", 0) or 0
      local h = mp.get_property_number("osd-height", 0) or 0
      local _, bar_h = metrics(w, h)
      if st.my >= h - bar_h then
        return
      end
    end
  end
  mp.commandv("cycle", "fullscreen")
end)

------------------------------------------------------------------
-- Klavye
------------------------------------------------------------------

local function bind(key, name, fn, repeatable)
  mp.add_forced_key_binding(key, name, fn, repeatable and { repeatable = true } or nil)
end

-- Boşluk: oynat/duraklat (video bitmişse baştan başlatır)
bind("SPACE", "rmp-space", function() play_pause(); poke() end)

------------------------------------------------------------------
-- Yeniden atanabilir kısayollar (Rust: Seçenekler → Kısayollar)
------------------------------------------------------------------
-- Rust bu 8 eylemin tuş atamalarını "%APPDATA%\rust-player\keymap.txt"
-- dosyasına "eylem=TUŞ" satırları halinde yazar. Burada dosya okunup
-- gerçek tuş bağları buna göre kurulur; dosya yoksa ya da bir eylem için
-- satır yoksa varsayılan tuş kullanılır. Dosya periyodik olarak yeniden
-- okunur, böylece Rust tarafında yapılan bir değişiklik mpv penceresi
-- kapatılıp açılmadan da (bir sonraki kontrolde) uygulanır.

local KEYMAP_ACTIONS = {
  {
    id = "volume_up", name = "rmp-vol-up", default = "UP", repeatable = true,
    fn = function() mp.commandv("osd-auto", "add", "volume", "5"); poke() end,
  },
  {
    id = "volume_down", name = "rmp-vol-down", default = "DOWN", repeatable = true,
    fn = function() mp.commandv("osd-auto", "add", "volume", "-5"); poke() end,
  },
  {
    id = "seek_back", name = "rmp-seek-back", default = "LEFT", repeatable = true,
    fn = function() mp.commandv("seek", "-10"); poke() end,
  },
  {
    id = "seek_fwd", name = "rmp-seek-fwd", default = "RIGHT", repeatable = true,
    fn = function() mp.commandv("seek", "10"); poke() end,
  },
  {
    id = "speed_up", name = "rmp-speed-up", default = "+",
    fn = function() step_speed(1) end,
  },
  {
    id = "speed_down", name = "rmp-speed-down", default = "-",
    fn = function() step_speed(-1) end,
  },
  {
    id = "next_track", name = "rmp-next", default = ">",
    fn = function() send("next") end,
  },
  {
    id = "prev_track", name = "rmp-prev", default = "<",
    fn = function() send("prev") end,
  },
}

local keymap_last_raw = nil

local function keymap_file_path()
  local appdata = os.getenv("APPDATA")
  if not appdata then return nil end
  return appdata .. "\\rust-player\\keymap.txt"
end

local function read_keymap_raw()
  local path = keymap_file_path()
  if not path then return nil end
  local f = io.open(path, "r")
  if not f then return nil end
  local content = f:read("*a")
  f:close()
  return content
end

local function parse_keymap(raw)
  local map = {}
  if raw then
    for line in raw:gmatch("[^\r\n]+") do
      local id, key = line:match("^([%w_]+)=(.*)$")
      if id and key and key ~= "" then
        map[id] = key
      end
    end
  end
  return map
end

-- Şu an hangi eylemin hangi fiziksel tuşa bağlı olduğunu tutar (çakışma
-- kontrolü ya da hata ayıklama için ileride işe yarayabilir).
local active_keymap = {}

local function apply_keymap()
  local raw = read_keymap_raw()
  local map = parse_keymap(raw)
  for _, a in ipairs(KEYMAP_ACTIONS) do
    mp.remove_key_binding(a.name)
    local key = map[a.id] or a.default
    active_keymap[a.id] = key
    local flags = a.repeatable and { repeatable = true } or nil
    mp.add_forced_key_binding(key, a.name, a.fn, flags)
  end
  keymap_last_raw = raw
end

apply_keymap()

mp.add_periodic_timer(1.0, function()
  local raw = read_keymap_raw()
  if raw ~= keymap_last_raw then
    apply_keymap()
  end
  local en = read_lang()
  if en ~= LANG_EN then
    LANG_EN = en
    render()
  end
end)

bind("+", "rmp-speed-up-1", function() step_speed(1) end)
bind("=", "rmp-speed-up-2", function() step_speed(1) end)
bind("KP_ADD", "rmp-speed-up-3", function() step_speed(1) end)
bind("-", "rmp-speed-down-1", function() step_speed(-1) end)
bind("KP_SUBTRACT", "rmp-speed-down-2", function() step_speed(-1) end)

bind(">", "rmp-next-1", function() send("next") end)
bind("NEXT", "rmp-next-2", function() send("next") end)
bind("<", "rmp-prev-1", function() send("prev") end)
bind("PREV", "rmp-prev-2", function() send("prev") end)

-- Sag tik: kucuk menu (Compact modu / Sabitle / Compact moddan cik).
-- Not: mpv'nin varsayilani sag tikla oynat/duraklat yapar; bu menu onun yerine gecer.
bind("MBTN_RIGHT", "rmp-right-click", function()
  if not has_file() then return end
  if st.ctx_menu then
    st.ctx_menu = false
  else
    st.ctx_menu = true
    st.ctx_x = st.mx
    st.ctx_y = st.my
    st.speed_menu = false
  end
  poke()
end)

-- Fare tekeri: normal modda ses +5 / -5, compact modda pencere boyutunu
-- buyutup kucultur.
local function wheel_on_speed_menu()
  local r = st.speed_menu and st.speed_menu_rect
  return r and hit(r, st.mx, st.my)
end

bind("WHEEL_UP", "rmp-wheel-up", function()
  if wheel_on_speed_menu() then
    step_speed(1, SPEED_FINE)
  elseif st.compact then
    resize_step(1)
  else
    mp.commandv("osd-auto", "add", "volume", "5")
    poke()
  end
end)
bind("WHEEL_DOWN", "rmp-wheel-down", function()
  if wheel_on_speed_menu() then
    step_speed(-1, SPEED_FINE)
  elseif st.compact then
    resize_step(-1)
  else
    mp.commandv("osd-auto", "add", "volume", "-5")
    poke()
  end
end)

------------------------------------------------------------------
-- Baslangic
------------------------------------------------------------------

mp.observe_property("track-list", "native", function(_, list)
  local n = 0
  if type(list) == "table" then
    for _, t in ipairs(list) do
      if t.type == "sub" then n = n + 1 end
    end
  end
  st.sub_count = n
end)

-- Video compact moddayken kapatılırsa (pencere kapanır, mpv çekirdeği açık
-- kalır) bir sonraki video compact olarak açılmasın: sessizce normale dön.
mp.observe_property("idle-active", "bool", function(_, idle)
  if idle and st.compact then
    restore_window_after_compact()
    st.compact = false
    st.pinned = false
    st.ctx_menu = false
  end
end)

mp.observe_property("osd-width", "number", function() render() end)
mp.observe_property("osd-height", "number", function() render() end)
mp.observe_property("pause", "bool", function() render() end)
mp.add_periodic_timer(0.1, function() render() end)

-- Rust tarafi bu isaretle betigin yuklendigini anlar (dosya = asil kanal,
-- user-data ozelligi calisirsa ekstra fayda saglar)
mp.set_property_native("user-data/rmp/ready", "1")
do
  local appdata = os.getenv("APPDATA")
  if appdata then
    local f = io.open(appdata .. "\\rust-player\\osc_ready.txt", "w")
    if f then
      f:write("1")
      f:close()
    end
  end
end
