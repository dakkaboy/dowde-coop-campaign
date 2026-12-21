# UI: кнопка «Кооператив» и экран лобби

## Файлы

- `mainmenu.screen` — переопределение `art\ui\screens\mainmenu.screen` (копия из `Engine.sga` + новая кнопка `btnCoop` «Кооператив» сверху списка; штатные 8 кнопок сжаты по вертикали, чтобы влезли 9).
- `coopmenu.screen` — новый экран `CoopMenu`: попап «Кооператив», поля `editCoopHost` / `editCoopPort` / `editCoopPassword`, кнопки `btnCoopHost` «Создать игру», `btnCoopJoin` «Подключиться», `btnCoopBack` «Назад», строка статуса `txtCoopStatus`.
- `src/kronuscoop_ui.cpp` — C++ DLL `KronusCoopUI.dll` (прокси экспортов модуля в `DXP3Mod.dll` + хук `UI::ScreenManager::Update` и обработчики кнопок).
- `src/build_ui.ps1` — сборка `cl.exe` из VS2022BuildTools с заголовками/библиотеками WindowsSDK28000; готовый DLL копируется в папку игры.

## Установка в игру

Файлы уже разложены:

- `<игра>\KronusCoop\Data\art\ui\screens\mainmenu.screen`
- `<игра>\KronusCoop\Data\art\ui\screens\coopmenu.screen`
- `<игра>\KronusCoopUI.dll`

Чтобы DLL загружалась, `DllName` активного модуля должен указывать на `KronusCoopUI` (наша DLL сама проксирует `GetDllInterface`/`GetDllVersion`/`MemManagerOverloads` в `DXP3Mod.dll`), либо `KronusCoopMod.dll` должен вызвать `LoadLibraryA("KronusCoopUI.dll")` при инициализации.

Важно: движок на старте грузит `DllName` **всех** `.module`-файлов (перечисление модов). Старые тестовые копии DLL с таким же хуком надо удалять из папки игры вместе с их `.module`, иначе хук ставит первая загруженная копия.

## Что пишет DLL

В `<игра>\KronusCoop\`:

- `coop_ui.log` — события: установка хука, привязка `btnCoop`, клики (события `type=2 state=1 value=0`), `loaded CoopMenu`, `coop screen activated/deactivated`, `ACTION host|join`.
- `coop_request.txt` — последнее нажатие «Создать игру» / «Подключиться» (перезапись, CRLF):
  ```
  ACTION=host            (или join)
  HOST=192.168.1.50
  PORT=7777              (только цифры)
  PASSWORD=secret
  ```
  Значения читаются из виджетов `editCoopHost/editCoopPort/editCoopPassword` через `UI::EditText::GetText` с фиктивным прокси `{0, 0, widget}` (см. notes/recon.md, «Сессия B2»).

## Сборка

```powershell
powershell -ExecutionPolicy Bypass -File ui\src\build_ui.ps1
```

Генератор `.screen`-файлов: `D:\Dev\AgentWork\scratch\dow-coop\build_ui.py` (+ `uiscreen.py`).
