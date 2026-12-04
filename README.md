# Dialed

Litet Windows-program för tangentbordet Deltaco DK490 (GAM-206). Det gör två saker:

- **Ratten** byter läge: Scroll, Volym och Zoom, och efter val även Sidled och Bildruta. Ett tryck byter läge och ett dubbeltryck är mute. Om Dialed inte körs är ratten en vanlig volymratt.
- **Belysningen**: fast färg, ljusstyrka, av/på och fabriksåterställning. Inställningen sparas i tangentbordets eget minne och ligger kvar även när Dialed inte körs.

Programmet ligger i aktivitetsfältet. Klicka på ikonen för menyn: lägen, Inställningar…, Starta med Windows och Avsluta.

## Köra

Hämta Windows x64-paketet från [Releases](https://github.com/StensioMedia/Dialed/releases), packa upp det i en egen mapp och kör `dialed.exe`. Bocka i **Starta med Windows** i menyn för att starta panelen från samma plats nästa gång du loggar in.

Det kan bara köras en Dialed åt gången. En andra start avslutas direkt.

## Anslut till Codex

`dialed-mcp.exe` är en separat lokal stdio-server. Registrera den med sökvägen till den uppackade filen:

```powershell
codex mcp add dialed -- "C:\Program\Dialed\dialed-mcp.exe"
```

Fråga till exempel ”Vilka rattlägen har jag aktiverat?” eller ”Vilken ljusstyrka är sparad?”. Verktyget `get_settings` läser inställningsfilen vid varje anrop. Svaret anger om värdena kommer från filen eller från standardinställningarna. Färgen och läget avser senast sparade värden. Ändringar av ratten och belysningen görs i Dialeds inställningsfönster.

## Bygga

Kräver Rust (stable, MSVC) och Windows SDK (för `rc.exe`, som bäddar in ikon, version och manifest).

```
cargo build --workspace --locked --release
cargo test --workspace --locked
cargo clippy --workspace --locked --all-targets -- -D warnings
python tests/architecture.py
python tests/mcp.py target/release/dialed-mcp.exe
```

Om du använder `CARGO_TARGET_DIR` finns programmen under `release` i den mappen. `dialed-config` äger TOML-formatet och normaliseringen. Desktopappen äger skrivning, återställning och kontakt med tangentbordet. Arkitekturtesterna kontrollerar beroendena mellan appen, inställningsmodellen och MCP-servern.

## Filer

Allt ligger i `%APPDATA%\Dialed\`:

| Fil | Innehåll |
|---|---|
| `config.toml` | Lägen, ordning, senaste läge, scrollhastighet, dubbeltrycksfönster, riktning, overlayposition och senaste färg. En trasig fil döps om till `config.toml.bad` och ersätts med standardvärden. |
| `dialed.log` | Programmets logg. Roteras när den blir stor. |
| `rgb.log` | Logg från `dialed rgb`. |

Dessutom skriver Dialed en post i registret under `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Dialed`, så att programmet syns i Windows lista över installerade appar, och (om du bockar i det) värdet `Dialed` under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.

## Avinstallera

Inställningar → Appar → Installerade appar → Dialed → Avinstallera, eller knappen **Avinstallera Dialed** under Allmänt i inställningsfönstret. Det tar bort autostarten, posten i Installerade appar, hela `%APPDATA%\Dialed\` och själva `dialed.exe`. Tangentbordets ljus ligger kvar. Mappen som exen låg i rörs inte, bara exe-filen. Samma sak från kommandoraden: `dialed uninstall` (frågar först) eller `dialed uninstall --yes`.

## Felsöka

- **Ratten gör inget särskilt, bara volym:** kontrollera att Dialed körs (ikonen i aktivitetsfältet) och läs `dialed.log`. Hooken installeras om var 60:e sekund, så efter en tung stund ska ratten komma tillbaka av sig själv.
- **Inställningsfönstret säger att tangentbordet inte hittas:** dra ur och sätt i kabeln. Stäng Deltacos webbverktyg, det delar enheten med Dialed.
- **Belysningen i testläge:** `dialed settings --dry-run` visar fönstret men skickar bara läsningar. `dialed settings --offline` rör inte tangentbordet alls.
- **Belysningen från kommandoraden:** `dialed rgb read` visar nuvarande inställning. Utan `--send` är allt dry-run: skrivningar visas men skickas inte. Kör `dialed rgb` utan kommando för hela listan. Fabriksåterställning kräver `dialed rgb reset --send --yes`.

## Licens

Dialeds egen kod distribueras under MIT. Beroendenas licenser finns i Windows-paketets `THIRD-PARTY-NOTICES.html`.
