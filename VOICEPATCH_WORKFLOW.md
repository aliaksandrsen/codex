# Voice patch release workflow

Эта инструкция описывает, как переносить локальный voice patch на следующий upstream-релиз Codex.

## Текущая модель веток

- `origin` — мой форк: `git@github.com:aliaksandrsen/codex.git`.
- `upstream` — оригинальный репозиторий: `git@github.com:openai/codex.git`.
- `upstream` настроен тянуть только `main`, чтобы не скачивать все ветки оригинального репозитория.
- Основные patch-ветки именуются по версии релиза:
  - `voicepatch-v0.128.0`
  - `voicepatch-v0.129.0`
  - `voicepatch-v0.130.0`

## Когда выходит новый релиз

Пример: текущий patch-релиз — `rust-v0.128.0`, новый upstream-релиз — `rust-v0.130.0`.

### 1. Забрать свежий upstream main

```bash
git fetch upstream
```

### 2. Забрать конкретный новый тег

```bash
git fetch upstream tag rust-v0.130.0
```

Проверить, что тег появился:

```bash
git tag --list 'rust-v0.130.0'
```

### 3. Создать новую patch-ветку от нового тега

```bash
git switch -c voicepatch-v0.130.0 rust-v0.130.0
```

Теперь ветка основана ровно на коде upstream-релиза `rust-v0.130.0`.

### 4. Перенести voice patch со старой ветки

Если предыдущая patch-ветка была основана на `rust-v0.128.0`:

```bash
git cherry-pick rust-v0.128.0..voicepatch-v0.128.0
```

Эта команда берёт все коммиты, которые есть в `voicepatch-v0.128.0`, но которых нет в `rust-v0.128.0`, и применяет их поверх текущей ветки `voicepatch-v0.130.0`.

### 5. Если появились конфликты

Посмотреть состояние:

```bash
git status
```

Исправить конфликтующие файлы вручную, затем:

```bash
git add <исправленные-файлы>
git cherry-pick --continue
```

Если перенос пошёл не туда и нужно откатиться:

```bash
git cherry-pick --abort
```

### 6. Проверить результат

```bash
git status
git log --oneline --decorate -10
```

Если нужно проверить Rust-часть:

```bash
cd codex-rs
cargo test
```

Или запустить конкретную проверку, которая подтверждает, что voice patch работает.

### 7. Запушить новую patch-ветку в форк

```bash
git push -u origin voicepatch-v0.130.0
```

После этого в форке остаются отдельные ветки под версии:

```text
voicepatch-v0.128.0
voicepatch-v0.130.0
```

## Короткая шпаргалка

```bash
git fetch upstream
git fetch upstream tag rust-v0.130.0

git switch -c voicepatch-v0.130.0 rust-v0.130.0

git cherry-pick rust-v0.128.0..voicepatch-v0.128.0

# если конфликты:
# правишь файлы
# git add <files>
# git cherry-pick --continue

git push -u origin voicepatch-v0.130.0
```

## Опционально: включить rerere

`rerere` позволяет Git запоминать, как уже решались конфликты. Это полезно, если похожие конфликты повторяются при переносе patch-ветки на новые релизы.

```bash
git config --global rerere.enabled true
```

Это глобальная настройка Git, поэтому включать её нужно осознанно.
