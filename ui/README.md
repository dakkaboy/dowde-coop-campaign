# UI: кнопка «Кооператив» и экран лобби

Функциональность портирована в Rust: `src/ui.rs` (крейт `kronus-coop-mod`, DLL `KronusCoopMod.dll`). Отдельная C++ DLL `KronusCoopUI.dll` больше не нужна и не используется. Файлы `src/kronuscoop_ui.cpp` и `src/build_ui.ps1` оставлены только как референс исходной реализации.

## Файлы

- `mainmenu.screen` (и копия в `mod\KronusCoop\Data\art\ui\screens\`) — переопределение `art\ui\screens\mainmenu.screen`: кнопка `btnCoop` «Кооператив» сверху списка, штатные 8 кнопок сжаты по вертикали.
- `coopmenu.screen` (и копия в `mod\KronusCoop\Data\art\ui\screens\`) — экран `CoopMenu`: попап «Кооператив», поля `editCoopHost` / `editCoopPort` / `editCoopPassword`, кнопки `btnCoopHost` «Создать игру», `btnCoopJoin` «Подключиться», `btnCoopBack` «Назад», строка статуса `txtCoopStatus`.
- `src/ui.rs` — хук `UI::ScreenManager::Update` в `UserInterface.dll`, привязка слушателей к виджетам, чтение полей, запись запроса.
- `src/kronuscoop_ui.cpp` — прежняя C++ реализация (референс, в сборке не участвует).

## Установка в игру

`build.ps1 -GameDir <папка игры>` копирует `KronusCoopMod.dll` и `mod\*` (включая `.screen`-файлы) в папку игры; `KronusCoop.module` / `KronusCoopDC.module` имеют `DllName = KronusCoopMod`.

## Что пишет DLL

В `<игра>\KronusCoop\`:

- `coop_ui.log` — установка хука, привязка `btnCoop`, открытие/закрытие `CoopMenu`, строки `ACTION host|join host=[…] port=[…] password=[…]`.
- `coop_request.txt` — последнее нажатие «Создать игру» / «Подключиться» (перезапись, CRLF, UTF-8):
  ```
  ACTION=host            (или join)
  HOST=192.168.1.50
  PORT=7777              (только цифры)
  PASSWORD=secret
  ```

## Сборка

```powershell
powershell -ExecutionPolicy Bypass -File build.ps1 -GameDir "<папка игры>"
```

Генератор `.screen`-файлов: `D:\Dev\AgentWork\scratch\dow-coop\build_ui.py` (+ `uiscreen.py`).
