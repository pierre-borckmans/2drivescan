# Wijzigingen

Alle belangrijke wijzigingen in 2DriveScan. De Engelse versie staat in `CHANGELOG.md`.

## Nog niet uitgebracht

- **Sneller opnieuw scannen en openen, met elke stap zichtbaar.** Een open scan opnieuw scannen begint vanaf die
  scan in plaats van de bewaarde kopie opnieuw te laden (zo'n 1,7 s minder op een volle schijf), en het scanscherm
  zegt nu wanneer het de vorige scan laadt, leest wat er veranderde en afrondt, in plaats van op nul te blijven
  staan. Een bewaarde scan openen toont een laadscherm, en de volumegegevens van `diskutil` worden gelezen terwijl
  de scan laadt.
- **Kijk in de schijfkopieën van Docker en OrbStack.** OrbStack, Docker Desktop, Colima, Podman en Rancher Desktop
  bewaren alles in één grote schijfkopie, die in de grafiek één blok was. Als de tool draait, vraagt 2DriveScan
  nu wat erin zit en gaat de schijfkopie open als een map: Docker-volumes, images, containers, buildcache en de
  Linux-machines van OrbStack, elk met hun grootte en of iets ze gebruikt, plus "VM-systeem en overig" voor de
  rest. De delen tellen altijd op tot wat de schijfkopie op schijf inneemt. Een tool die niet draait wordt nooit
  gestart: de schijfkopie zegt dan "start OrbStack om erin te kijken" (of dat de tool niet is geïnstalleerd).
  Ongebruikte volumes, ongebruikte images, buildcache en gestopte containers kun je met een knop Uitvoeren
  verwijderen. Net als bij het legen van de prullenmand zie je eerst wat er weggaat en hoeveel dat vrijmaakt, en de
  opdracht draait alleen op de engine van die schijfkopie. Een Linux-machine verwijdert de app nooit: hij toont de
  opdracht `orb delete` om te kopiëren. De Docker-opruimsuggestie raadt `docker system prune` niet meer aan; die
  laat volumes staan.
- **De open scan blijft actueel (macOS).** Zolang de app open is, volgt hij de wijzigingen die macOS meldt voor
  de gescande map. Een paar seconden nadat het rustig wordt, leest hij alleen de gewijzigde mappen en werkt hij de
  scan op de achtergrond bij: geen scanscherm, en de map waarin je zit, de lijst en de verzamelbak blijven waar
  ze zijn. Groottes, de gebruiksbalk en de verborgen ruimte gaan mee, en klonen blijven één keer tellen (alleen
  nieuwe of gewijzigde klonen worden opnieuw gemeten). In de statusregel staat een klein "Actueel" / "Bijwerken…".
  Er wordt niets bijgewerkt zolang een scan, een zoektocht naar dubbele bestanden of een verplaatsing naar de
  prullenmand loopt. Raakt macOS het spoor van de wijzigingen kwijt en kan zijn wijzigingslog het gat niet vullen,
  dan meldt de statusregel "Wijzigingen gevonden" met een link Vernieuwen die op de achtergrond elke map
  controleert. "Veranderingen" blijft vergelijken met je laatste echte scan; de bijgewerkte scan wordt om de paar
  minuten bewaard en bij afsluiten, zodat de volgende start ermee begint. Uitzetten kan in Instellingen → Scans →
  "Scan actueel houden".
- **De prullenmand legen vanuit de app.** Items naar de prullenmand verplaatsen maakt niets vrij tot je de
  prullenmand leegt, dus de opruimsuggestie Prullenmand en de melding na "Naar prullenmand" hebben nu een knop
  "Prullenmand legen". Die meet wat de prullenmand op de schijf inneemt en vraagt "N items (grootte) in de
  prullenmand definitief verwijderen?" voor er iets verdwijnt. Op een Mac leegt de Finder de prullenmand (op elke
  schijf en in iCloud Drive), dus de eerste keer vraagt macOS of 2DriveScan de Finder mag aansturen. Op Windows
  wordt de prullenbak van elke schijf geleegd, op Linux elke prullenmandmap. Daarna verdwijnen de items uit de open
  scan, wordt de scan opnieuw bewaard en wordt de vrije ruimte opnieuw gelezen. De melding na "Naar prullenmand"
  zegt niet meer dat de ruimte vrij is: ze zegt hoeveel het legen van de prullenmand vrijmaakt.
- **APFS-klonen tellen één keer.** Op een Mac deelt een kopie gemaakt met `cp -c` of Dupliceer in de Finder haar
  blokken met het origineel, dus vijf klonen van een schijfkopie van 12 GB nemen 12 GB in, geen 60. 2DriveScan
  telde ze toch allemaal op. Exacte klonen in één map tellen nu één keer (die met de kleinste naam houdt de
  grootte, de andere tonen "Kloon van ..."). Klonen verspreid over meerdere mappen, en klonen die daarna zijn
  aangepast, gaan af van het scantotaal, het midden van de grafiek en de verborgen ruimte. Exacte klonen worden
  gegroepeerd op hun APFS-kloon-id. Voor aangepaste klonen vraagt 2DriveScan aan macOS waar de blokken van elk
  bestand op de schijf staan en telt het elk blok één keer, zodat VM-schijfkopieën die gekloond zijn van een
  basiskopie die zelf uit oudere generaties is opgebouwd, juist optellen. Dat duurt een paar seconden aan het eind
  van een scan ("Gedeelde ruimte van klonen meten"). Alleen bestanden die het niet kan openen krijgen nog een
  schatting op bestandslengte of naam, gemarkeerd met ~. Blokken die meerdere bestanden delen, worden gelijk over
  die bestanden verdeeld: drie VM-schijfkopieën gekloond van een basiskopie van 12 GB nemen er elk 4 GB van. Zo
  tellen de regels van een map altijd op tot de map, komen de percentages op 100% en passen de stukken van de
  grafiek bij de getallen, tot aan het scantotaal. Die grootte staat overal: in de lijst, de grafiek,
  zoekresultaten, Bestandstypen, Veranderingen, de verzamelbak en de CSV-export. De tooltip geeft het eerlijke deel van een
  item, wat het verplaatsen naar de prullenmand vrijmaakt, en de grootte met gedeelde blokken volledig meegeteld.
  De tooltip van de gebruiksbalk toont hoeveel er meer dan eens geteld was. Tooltips, lijstregels, de verzamelbak
  en de bevestiging voor de prullenmand vertellen hoeveel het verplaatsen echt vrijmaakt. Verzamel je meerdere
  klonen van één kopie, dan telt de verzamelbak de blokken die alleen zij gebruiken één keer als vrijgemaakt.
  Dubbele bestanden toont geen klonen meer die al hun ruimte delen, en de CSV-export heeft achteraan twee nieuwe
  kolommen, "Frees (bytes)" en "Full size (bytes)".
- **Veel snellere herscans op macOS.** macOS houdt bij welke mappen veranderen (FSEvents). Een herscan vraagt
  nu wat er sinds de vorige scan veranderd is, leest alleen die mappen en neemt de rest over zonder de schijf aan
  te raken. De statusbalk meldt dat ("120 gewijzigde mappen bijgewerkt in 0,4 s"). Is dat logboek niet
  betrouwbaar (gebeurtenissen gemist, het logboek van het volume is gewist, de vorige scan is ouder dan 30
  dagen), dan controleert 2DriveScan zoals vroeger elke map. Een bestand dat groeit in een verder ongewijzigde map
  wordt nu ook opgemerkt.
- **Verborgen ruimte uitgesplitst.** Op macOS krijgen de andere volumes op dezelfde schijf (Preboot, Recovery,
  VM, Update, of volumes die je zelf hebt toegevoegd, zoals een Nix-store) nu een eigen segment met naam en
  grootte, en een tooltip vertelt waar elk volume voor is. Alleen wat overblijft heet nog verborgen ruimte. Ook de
  gebruiksbalk bovenaan toont verborgen ruimte nu als gearceerd stuk; beweeg erover voor de uitsplitsing.
- **Snapshots en vrij te maken ruimte.** Op een Mac toont de gebruiksbalk nu de ruimte die macOS eerst moet
  vrijmaken (vrij te maken snapshots, caches, bestanden die ook in iCloud staan). Klik op de balk of op het segment
  verborgen ruimte voor de lokale APFS-snapshots van de schijf, gegroepeerd als Time Machine, macOS-update of andere
  apps, met wat je eraan kunt doen: een Terminal-opdracht om te kopiëren voor Time Machine, een knop naar
  Software-update voor een update die nog klaarstaat. macOS meldt niet hoeveel ruimte één snapshot inneemt, dus
  2DriveScan toont dat niet, en het verwijdert zelf nooit snapshots.
- **Controle op volledige schijftoegang.** 2DriveScan controleert nu of het volledige schijftoegang heeft. Staat
  die aan, dan vraagt de statusbalk er niet meer om als er alleen systeemmappen van macOS (die geen enkele app kan
  lezen) ongelezen blijven, en Instellingen toont of de toegang aanstaat.
- **Beschermde mappen.** Systeemmappen (`/System`, `/usr`, `/private`, `C:\Windows`, ...) en belangrijke mappen
  zoals de thuismap, `~/Library`, Programma's en Downloads zijn vergrendeld: ze tonen een klein slotje en kunnen
  niet in de Verzamelaar of naar de prullenmand. Binnen de mappen die alleen zelf vergrendeld zijn (Library,
  Downloads, ...) kan alles nog weg, dus de opruimsuggesties blijven werken.
- **Opruimen voor ontwikkelaars.** Het tabblad **Opruimen** heeft een groep Ontwikkeltools met meer plekken:
  Rust-`target`-mappen (alleen naast een `Cargo.toml`), virtuele Python-omgevingen (`.venv`/`venv` met een
  `pyvenv.cfg`), `__pycache__`, apparaatondersteuning van Xcode, en de caches van Bun, Maven, VS Code, Hugging
  Face- en LM Studio-modellen. Ruimte die een tool zelf beheert gaat nooit naar de prullenmand. Voor de
  schijfkopie van Docker, de Nix-store, simulatorapparaten, Homebrew, pnpm, uv, Go, rustup, Ollama en de Android
  SDK toont het tabblad de grootte en de opdracht die de ruimte vrijmaakt, met een knop **Kopieer opdracht**.
  2DriveScan voert die opdrachten nooit zelf uit.

## 0.5.0 – 2026-11-08

- **Wat er veranderd is sinds de vorige scan.** 2DriveScan bewaart de vorige scan van elke schijf of map en
  vergelijkt: het nieuwe tabblad **Veranderingen** toont wat er gegroeid, gekrompen of nieuw is, en
  **Veranderingen** kleurt de grafiek daarnaar (rood gegroeid, turquoise gekrompen, roze nieuw). Ook de tooltips
  tonen de verandering.
- **Dubbele bestanden.** Het tabblad **Duplicaten** zoekt bestanden met precies dezelfde inhoud onder de open map:
  eerst op grootte, dan op begin en eind, dan op de hele inhoud. Ook hernoemde kopieën worden gevonden; harde
  links tellen niet als kopie. Verzamel de extra kopieën van één groep of van alle groepen; het origineel blijft.
- **Opruimsuggesties.** Het tabblad **Opruimen** toont plekken waar ruimte blijft hangen: app-caches,
  logbestanden, Xcode-builddata en -archieven, simulatorcaches, back-ups van iPhone en iPad, caches van
  npm/Gradle/Cargo, `node_modules`-mappen, downloads die 3 maanden niet zijn gewijzigd, en de prullenmand. Met één
  klik in de verzamelbak; er gaat niets weg zonder jouw bevestiging.
- **Treemap.** Wissel de grafiek tussen de sunburst en een treemap (geneste vakken), naast de kleurknoppen of in
  de instellingen.
- **Leeftijdsfilter.** De grootste bestanden kun je beperken tot bestanden die 3 maanden, 6 maanden, 1 of 2 jaar
  niet zijn gewijzigd, en ze tonen wanneer ze voor het laatst zijn gewijzigd.
- **Mappen uitsluiten.** Klik met rechts op een map en kies **Uitsluiten van scans**, of beheer de lijst in
  Instellingen › Scans. Bij een hele schijf telt uitgesloten ruimte als verborgen ruimte.
- **Exporteren als CSV.** De nieuwe knop naast de mapnaam bewaart de mappen (en bestanden vanaf 1 MB) met
  groottes en datums als CSV-bestand.

Bewaarde scans bevatten nu bestandsdatums; de eerste scan na de update leest daarom alles één keer opnieuw.

## 0.4.0 – 2026-11-04

- **Instellingen.** Een nieuw instellingenvenster (het tandwiel in de titelbalk, of Ctrl/⌘ + ,) met:
  - **Updates:** zie welke versie je hebt, controleer op een nieuwe, installeer die met één klik en zet het
    controleren bij het opstarten aan of uit.
  - **Thema** (systeem, licht, donker) en **taal** (systeem, English, Nederlands), direct toegepast.
  - **Groottes** in eenheden van 1000 of 1024, of automatisch zoals je systeem.
  - **Grafiek:** kleuren per map of per bestandstype (wordt onthouden), 4 tot 7 mapniveaus, en animaties aan
    of uit.
  - **Bewaarde scans:** zie hoeveel ruimte ze innemen en verwijder ze.
  - **Over:** links naar de website, GitHub, de wijzigingen en de formulieren voor problemen en ideeën, en de
    sneltoetsen.
- Het tandwiel krijgt een stip als er een nieuwe versie is.
- Opgelost: primaire knoppen verloren hun kleur als je erover bewoog, waardoor de tekst in licht thema
  slecht leesbaar was.

## 0.3.0 – 2026-11-04

- **Automatische updates.** 2DriveScan kijkt bij het opstarten of er een nieuwe versie is en installeert die met
  één klik ("Installeren en herstarten"), met een voortgangsbalk. Updates zijn ondertekend; alles zonder
  geldige handtekening wordt geweigerd. Werkt voor alle installers: macOS, Windows (setup.exe en .msi) en
  Linux (.deb, .rpm, AppImage).
- Het startscherm heeft **Controleren op updates** en een schakelaar om het automatisch controleren uit te zetten.
- Tijdens een scan worden geen updates geïnstalleerd.

Deze versie moet je één keer zelf installeren; daarna werkt 2DriveScan zichzelf bij.

## 0.2.1 – 2026-11-03

- Opgelost: een afgemaakte scan werd als "onafgemaakt" bewaard als sommige mappen niet gelezen konden worden
  (normaal op macOS zonder volledige schijftoegang). De app ging dan terug naar het startscherm in plaats van
  het resultaat te tonen. Gebruik één keer **Scan voortzetten** om hem af te maken; de voortgang die je al
  hebt, blijft bewaard.

## 0.2.0 – 2026-11-03

Veel snellere scans, en je hoeft niet meer bij nul te beginnen.

- **Cloudbestanden worden niet meer gedownload.** Op macOS liet het scannen van iCloud Drive en andere
  cloudmappen het systeem alles downloaden wat alleen in de cloud stond. Daardoor kon een scan een half uur
  duren. Die mappen worden nu overgeslagen; bestanden die niet gedownload zijn, nemen toch geen schijfruimte in.
- **Snellere macOS-scanner** die namen, groottes en datums van veel bestanden per systeemaanroep leest
  (`getattrlistbulk`).
- **Scans worden bewaard.** Het startscherm laat zien wanneer elke schijf het laatst gescand is; open het
  resultaat meteen.
- **Snel opnieuw scannen.** Een nieuwe scan leest alleen de mappen die sinds de vorige scan veranderd zijn en
  neemt de rest over: meestal seconden in plaats van minuten. Houd Alt/Option ingedrukt bij Opnieuw scannen
  voor een volledige scan.
- **Onderbroken scans gaan verder.** Stop een scan of sluit de app, en de volgende scan gaat verder waar hij
  gebleven was.

## 0.1.1 – 2026-11-03

- De macOS-app is nu ondertekend met een Developer ID-certificaat en genotariseerd door Apple. Hij opent
  daardoor zonder beveiligingswaarschuwingen.

## 0.1.0 – 2026-11-03

De eerste publieke versie.

- **Interactieve sunburst** van elke schijf of map, met soepel geanimeerd inzoomen.
- **Snelle parallelle scanner** in Rust die de echte ruimte op schijf telt en harde links correct verwerkt.
- **Verborgen ruimte**: gebruikte ruimte die bij geen enkel bestand hoort, krijgt een eigen segment.
- **Zijpaneel** met mapinhoud, de grootste bestanden, een verdeling per bestandstype en zoeken.
- **Kleur per map of per bestandstype.**
- **Verzamelbak**: sleep items erheen en verplaats ze in één keer naar de prullenmand of prullenbak.
- Licht en donker thema, Engels en Nederlands.
- Installers voor macOS (universal), Windows (x64, ARM64) en Linux (deb, rpm, AppImage voor x64 en ARM64).
