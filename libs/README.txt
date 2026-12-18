Bu klasore libmpv dosyalarini koyun:

  1) libmpv-2.dll   (veya indirdiginiz pakette adi neyse, ornegin mpv-2.dll)
  2) mpv.lib        (derleyicinin baglanmak icin kullandigi "import library")

mpv.lib nasil elde edilir:
  - Secenek A: paketteki "libmpv.dll.a" dosyasinin adini "mpv.lib" yapin.
  - Secenek B: "x64 Native Tools Command Prompt for VS" acip bu klasorde:
        lib /def:mpv.def /name:libmpv-2.dll /out:mpv.lib /MACHINE:X64
    (/name: degeri DLL dosyasinin birebir adi olmali; mpv.def paketin icinde gelir)

cargo build sirasinda .dll dosyalari otomatik olarak exe'nin yanina kopyalanir.
