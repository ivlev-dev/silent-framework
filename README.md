# Silent Framework

Легковесный фронтенд-фреймворк с гранулярной реактивностью, компилируемым JSX, MVVM и compile-time DI.

## Возможности

- Сигналы, мемо, эффекты, батчинг и точечные обновления DOM без виртуального DOM.
- Stage-3 декораторы `@reactive`, `@computed`, `@watch`.
- Глубокая реактивность объектов и массивов, включая `push`, `splice`, `sort`.
- MVVM: ViewModel получает состояние и логику через async DI; view без ViewModel разрешён.
- Строгий MVVM: компилятор запрещает во view реактивное состояние, side effects и свободные функции (опция `mvvm`, по умолчанию `"error"`).
- Реактивная деструктуризация props: `const { value } = props` компилируется в чтения исходного объекта.
- Динамические SVG-дети (`For`, `.map()`, компоненты) и текстовая интерполяция в `<style>`/`<script>`.
- DI без декораторов: интерфейсы, автопоиск реализаций, скоупы, кеш промисов, обнаружение циклов.
- Компилятор на Rust + `swc_core` и нативный Node-API addon.
- Vite 8 плагин с полной компиляцией TS/TSX и HMR.
- Прелоадеры на уровне view и HMR с сохранением состояния.
- `For`, `Index`, `Show`, `Switch`/`Match`, `ErrorBoundary`: keyed- и неключевые списки, условный рендер и границы ошибок.
- `Suspense` и `lazy`: асинхронные границы и отложенная загрузка модулей.
- SSR без внешних DOM-зависимостей (`@ivlev-dev/silent-server`), `renderToStream` и гидрация без вспышки прелоадера.
- `<title>`, `<meta>` и `<link>` из любого компонента выносятся в `<head>` — как в React 19, с SSR-поддержкой.
- Опциональный `@ivlev-dev/silent-router`: класс `Router`, компоненты `Link`/`RouterView`, guards/loaders и memory history для SSR.
- Опциональный `@ivlev-dev/silent-validation`: декораторы + валидация из TS-типов через Vite-плагин `@ivlev-dev/silent-validation-vite` (`@Required`, `@IsEmail`, `@Min` — всего 51 правило, `accessor`-поля без дублирования типов), кастомные сообщения, встроенные ru/en и интеграция с i18n.
- Опциональный `@ivlev-dev/silent-form`: реактивные формы на тех же `accessor`-декораторах — метаданные полей (`@Label`, `@Placeholder`, `@Hint`, `@Required`), вложенные формы, серверные ошибки и асинхронная готовность полей.
- Опциональный `@ivlev-dev/silent-protocol`: бинарный протокол вместо JSON — схема из класса, без имён полей, bitmap optional, oneof, массивы/map/set/nested; TS, Rust и Kotlin.
- Справочник API с автопроверкой полноты (`pnpm api:check`).

## Установка

Одной командой — метапакет с рантаймом и плагином:

```bash
pnpm add @ivlev-dev/silent
pnpm add -D vite typescript
# для SSR:
pnpm add @ivlev-dev/silent-server
```

Точечная установка:

```bash
pnpm add @ivlev-dev/silent-core
pnpm add -D @ivlev-dev/silent-vite vite typescript
# для SSR:
pnpm add @ivlev-dev/silent-server
# для валидации:
pnpm add @ivlev-dev/silent-validation
# для валидации из TS-типов:
pnpm add -D @ivlev-dev/silent-validation-vite
# для форм:
pnpm add @ivlev-dev/silent-form
# протокол:
pnpm add @ivlev-dev/silent-protocol
pnpm add -D @ivlev-dev/silent-protocol-vite
```

```ts
import { defineConfig } from "vite";
import { silent } from "@ivlev-dev/silent-vite";

export default defineConfig({
  plugins: [silent()],
});
```

### Платформы нативного addon

Компилятор поставляется нативным addon'ом `@ivlev-dev/silent-swc`. В npm-пакете есть готовые бинарники только для **`linux-x64-gnu`** и **`win32-x64-msvc`**. На macOS (`x64`/`arm64`), `linux-arm64`, `win32-arm64`, musl и других платформах addon нужно собрать локально из исходников: понадобится Rust (stable) и инструкция [`docs/api/swc.md`](./docs/api/swc.md#сборка) (в репозитории — `pnpm --filter @ivlev-dev/silent-swc build`). Без собранного бинарника `@ivlev-dev/silent-vite` завершится ошибкой с подсказкой о сборке.

При установке метапакета плагин доступен и оттуда: `import { silent } from "@ivlev-dev/silent"`. Оттуда же реэкспортируется роутер: `import { Router, RouterView, Link } from "@ivlev-dev/silent"`.

В библиотечных пакетах внутренние `@ivlev-dev/silent-*` объявлены как peer-зависимости с диапазоном `>=0.14.0 <0.15.0` (метапакет ставит их как обычные зависимости): патч-версии совместимы, а `0.15.0` требует согласованного обновления. npm 7+ и pnpm ставят такие peer-зависимости автоматически.

По умолчанию плагин компилирует TS/TSX с `target: "es2024"`, включает source maps и HMR.

## Валидация

```ts
import { validate, IsEmail, IsInt, Max, Min, Required } from "@ivlev-dev/silent-validation";

class User {
  @Required() @IsEmail() public accessor email!: string;
  @IsInt() @Min(0) @Max(120) public accessor age!: number;
}

const user = new User();
user.email = "user@example.com";
user.age = 30;

const result = validate(user);
if (!result.valid) {
  console.log(result.errors[0]?.message);
}
```

Пакет не зависит от core: декораторы вешаются на поля, валидация вызывается явно (`validate`/`validateAsync`), сообщения настраиваются через `configureValidation` с резолвером i18n. Типы `accessor`-полей можно не дублировать декораторами — плагин `validation()` из `@ivlev-dev/silent-validation-vite` читает TS-аннотации на сборке и проверяет их в рантайме. Для валидации из типов класс наследуется от `ValidationModel`: плагин генерирует схему только для потомков (наследование может быть многоуровневым). В 0.12.0 добавлены `safeParse`/`safeParseAsync` (результат без исключения), `validatePartial`/`validateProperty` с async-вариантами и декоратор `@ValidateOnSet` для проверки при присваивании. Сообщения поддерживают плюрализацию через `Intl.PluralRules` и асинхронный резолвер (только в async-проверках). Подробнее — [`docs/api/validation.md`](./docs/api/validation.md).

## Формы

`@ivlev-dev/silent-form` строит реактивные формы на тех же stage-3 `accessor`-декораторах и правилах валидатора:

```ts
import { Field, Form, IsEmail, Label, Required } from "@ivlev-dev/silent-form";

class LoginForm extends Form {
  @Field()
  @Label("Email")
  @Required()
  @IsEmail()
  public accessor email = "";
}

const form = new LoginForm();
const email = form.getFieldProps("email");

email.onChange({ currentTarget: { value: "user@example.com" } });
await form.onSubmit((submitted) => api.login(submitted.values))();
```

`getFieldProps` отдаёт реактивные `value`, `label`, `placeholder`, `hint`, `error`, `isReady`, `isValid`, `isValidating` и обработчики `onInput`/`onChange`/`onBlur`, а также DOM-`id` по умолчанию `${className}-${path}` (`LoginForm-email`). Имя класса может измениться при минификации, поэтому для стабильных id (минификация, SSR) задавайте `formId`: `new LoginForm({ formId: "login" })` даёт `login-email`. Вложенные формы подключаются через `@FormField()` — значения, ошибки и готовность агрегируются, пути типизированы (`address.city`); серверные ошибки ставятся `setFieldErrors` и снимаются при изменении значения. Подробнее — [`docs/api/form.md`](./docs/api/form.md), полный пример — [`examples/forms`](./examples/forms).

## Протокол

`@ivlev-dev/silent-protocol` — бинарный формат вместо JSON: схема — сам класс, на wire нет имён полей, значения идут в порядке сортировки по имени.

```ts
import { decode, encode, ProtocolModel } from "@ivlev-dev/silent-protocol";

class Address extends ProtocolModel {
  public accessor city: string = "";
  public accessor zip: number = 0;
}

class User extends ProtocolModel {
  public accessor name: string = "";
  public accessor age: number = 0;
  public accessor address: Address = new Address();
  public accessor email: string | undefined = undefined;
}

const user = new User();
const bytes = encode(user);
const restored = decode(User, bytes);
```

Схема и статические кодеки генерируются плагином `protocol()` из `@ivlev-dev/silent-protocol-vite`; поддерживаются массивы, map/set, вложенные классы, optional/bitmap, oneof через enum, `Date`, `bigint` и typed arrays. Тот же формат реализован в Rust и Kotlin. Подробнее — [`docs/protocol.md`](./docs/protocol.md).

## Компонент и ViewModel

```tsx
import { computed, reactive, ViewModel, watch } from "@ivlev-dev/silent-core";

function CounterPreloader() {
  return <span>Загрузка...</span>;
}

export class CounterVM extends ViewModel<{ step: number }> {
  @reactive accessor count = 0;

  @computed get double() {
    return this.count * 2;
  }

  @watch((vm: CounterVM) => vm.count, { immediate: true })
  onCount(next: number, prev: number | undefined): void {
    console.log(prev, next);
  }

  increment(): void {
    this.count += this.props.step;
  }
}

export function Counter(
  this: { vm: CounterVM; preloader: typeof CounterPreloader },
  props: { step: number },
) {
  return (
    <div>
      <button onClick={() => this.vm.increment()}>+</button>
      <span>{this.vm.count}</span>
      <span>{this.vm.double}</span>
    </div>
  );
}
```

`vm` и `preloader` извлекаются из `this`-типа компилятором. `<Counter step={2} />` типизируется без параметра `vm`.

Если `preloader` не указан, используется глобальный прелоадер или пустой якорь. Опция плагина `requirePreloader: true` делает его обязательным.

## Строгий MVVM

ViewModel не обязателен: view без `this.vm` разрешён и считается синхронным компонентом. Компилятор проверяет, что во view остаётся только логика отображения.

Во view разрешены:

- `return <JSX>`, тернарники, `&&`/`||`, `if`/`else` с `return`;
- `const` от `props`, `this.vm` и литералов;
- `.map`/`.filter`/`.flatMap` для списков;
- инлайн-обработчики, делегирующие в `this.vm.*`;
- `Head({...})` как вызов метаданных.

Во view запрещены:

- реактивные примитивы: `createSignal`, `createMemo`, `createEffect`, `createRenderEffect`, `createRoot`, `onCleanup`, `on`, `batch`, `untrack`, `deepReactive`, `createResource`;
- декораторы `@reactive`/`@computed`/`@watch`, `let`/`var`, присваивания, циклы, `try`/`catch`, `throw`, `async`/`await`, генераторы, `new`, локальные функции;
- side effects: `document`, `window`, `globalThis`, `fetch`, `setTimeout`, `console`, storage и другие глобальные обращения;
- свободные функции в модуле, где есть view.

Реактивные примитивы допустимы только внутри классов — в полях, методах, конструкторе и `static`-блоках; на верхнем уровне модуля и в свободных функциях они запрещены. Любые хуки `use*` компилятор отклоняет; `useId` удалён из core — используйте `createId`.

Опция плагина `mvvm` выбирает режим проверки:

```ts
silent({ mvvm: "error" }); // по умолчанию: нарушение валит сборку
silent({ mvvm: "warn" });  // предупреждения без остановки сборки
silent({ mvvm: "allow" }); // проверка отключена: прежнее поведение, бенчмарки
```

Проверка выполняется только компилятором: runtime-защиты нет. `view: false` и строгий MVVM — разные вещи: `view: false` вырезает view/VM-рантайм из бандла, а `mvvm` проверяет код view и на состав рантайма не влияет. Это ломающее изменение для 0.15.0: view с локальным состоянием нужно переписать на ViewModel.

## Списки и условия

```tsx
<For each={this.vm.items}>{(item) => <li>{item.name}</li>}</For>
<Index each={this.vm.numbers}>{(value) => <li>{value()}</li>}</Index>
<Show when={this.vm.ready} fallback={<b>нет</b>}>готово</Show>
<Switch fallback={<span>неизвестно</span>}>
  <Match when={this.vm.status === "error"}><ErrorView /></Match>
  <Match when={this.vm.status === "ok"}><ContentView /></Match>
</Switch>
<ErrorBoundary fallback={(error, reset) => <button onClick={reset}>{String(error)}</button>}>
  <Profile />
</ErrorBoundary>
```

- `For` — keyed-список: узлы привязаны к значениям, перестановки сохраняют DOM.
- `Index` — неключевой список: узлы закреплены за позициями, обновляется только содержимое.
- `Show` и `Switch`/`Match` — условный рендер; `Match` выбирается первой правдивой веткой.
- `ErrorBoundary` ловит синхронные ошибки рендера и асинхронные ошибки дочерних view; `reset()` повторяет рендер.

## Suspense и lazy

```tsx
import { lazy, Suspense } from "@ivlev-dev/silent-core";

const Profile = lazy<{ id: number }>(() => import("./profile"));

export function App() {
  return (
    <Suspense fallback={<span>Загрузка...</span>}>
      <Profile id={1} />
    </Suspense>
  );
}
```

`Suspense` держит fallback, пока не завершатся все асинхронные view внутри. `lazy` кеширует загрузку модуля на обёртку, поддерживает `preloader` и `onError` в опциях.

## SSR и гидрация

Серверный рендер не тащит jsdom или linkedom: в `@ivlev-dev/silent-server` собственный мини-DOM (парсер шаблонов компилятора, документ, TreeWalker, сериализатор).

```ts
import { renderToString } from "@ivlev-dev/silent-server";
import { App } from "./app";

const { html, head } = await renderToString(App, { props: { title: "Hi" } });

const page = `<!doctype html><html><head>${head}</head><body><div id="app">${html}</div></body></html>`;
```

`<title>`, `<meta>` и `<link>` можно рендерить прямо во view — они уедут в `head`, а в SSR попадут в `head` результата:

```tsx
export function Page(this: { vm: PageVM }, props: { name: string }) {
  return (
    <div>
      <title>{`Профиль ${props.name}`}</title>
      <h1>{props.name}</h1>
    </div>
  );
}
```

Несколько одновременных заголовков не дедуплицируются (как в React 19 — рендерите один), `<title>` внутри `<svg>` и метаданные с `itemProp` не выносятся.

Тело можно отдавать чанками через `renderToStream` — `head` приходит в `onHead` до первого чанка:

```ts
import { renderToStream } from "@ivlev-dev/silent-server";

const stream = renderToStream(App, {
  onHead: (head) => res.write(`<!doctype html><html><head>${head}</head><body>`),
});

for await (const chunk of stream) {
  res.write(chunk);
}
res.end("</body></html>");
```

Рендер дожидается асинхронных ViewModel, `Suspense` и `lazy`, сериализует дерево с якорями и серверными маркерами атрибутов. Вызовы сериализуются внутренней очередью, DOM-глобалы живут только на время рендера.

На клиенте используйте `hydrate` вместо `mount`:

```ts
import { hydrate } from "@ivlev-dev/silent-core";

void hydrate("#app", App, { props: { title: "Hi" } });
```

`hydrate` не трогает серверную разметку, пока не завершатся все асинхронные ViewModel, и **переиспользует серверные узлы**: шаблоны, компоненты, списки, `Show`, `Suspense` и `lazy` адоптируют существующую разметку и привязывают к ней эффекты. При несовпадении формы узла ближайший view отказывается от адоптации и рендерится клиентски; ошибка приходит в `onMismatch`.

Для SSR-сборки Vite держите рантайм внешним, иначе приложение получит вторую копию рантайма и гидрация не дождётся компонентов:

```ts
export default defineConfig({
  plugins: [silent()],
  ssr: {
    external: ["@ivlev-dev/silent-core", "@ivlev-dev/silent-di", "@ivlev-dev/silent-reactivity", "@ivlev-dev/silent-server"],
  },
});
```

## API

Полный справочник: [`docs/api/index.md`](./docs/api/index.md). Проверка полноты — `pnpm api:check`: скрипт сверяет экспорты `dist/*.d.ts` с документацией и падает при расхождениях.

## Реактивность

```ts
import { batch, createEffect, createSignal } from "@ivlev-dev/silent-reactivity";

const [count, setCount] = createSignal(0);
createEffect(() => console.log(count()));
batch(() => {
  setCount(1);
  setCount(2);
});
```

`@reactive accessor user = { name: "Ann", address: { city: "Moscow" } }` создаёт отдельный сигнал на каждое вложенное свойство. Изменение `user.address.city` не перезапускает эффекты, читающие `user.name`.

## DI

```ts
import type { Store } from "./types";

export class Service {
  constructor(private readonly store: Store) {}
}
```

Сканер индекса находит `class MemoryStore implements Store`, и конструктор компилируется в фабрику с разрешением реализации. Поддерживаются `singleton`, `transient`, `scoped`, `peek`, `has`, `dispose`, `CircularDependencyError`.

## HMR

В dev-режиме компилятор внедряет `import.meta.hot.accept`. При изменении view сохраняется ViewModel и состояние сигналов. При изменении модуля ViewModel создаётся новый экземпляр с переносом значений `@reactive`-полей.

## Опции плагина

```ts
silent({
  include: /\.(ts|tsx|js|jsx)$/,
  exclude: /node_modules/,
  root: process.cwd(),
  swc: {
    jsc: { target: "es2020" },
    minify: false,
  },
  requirePreloader: false,
  hmr: true,
  index: true,
  view: true,
  hydrate: true,
  mvvm: "error",
});
```

`swc` принимает опции компилятора SWC. JSX всегда компилируется рантаймом Silent Framework.

`view: false` отключает view/VM-рантайм и его lazy-чанк. Используй это только если в приложении нет компонентов с ViewModel: стартовый бандл уменьшается примерно на 3 KB min, но `mount`/`hydrate` с VM-компонентом бросят ошибку.

`hydrate: false` вырезает клиентскую гидрацию: ветки `isHydrating`, прокси и вспомогательные модули не попадают в стартовый чанк (в bench около −0.7 KB gzip). Тяжёлый гидрационный рантайм при этом не попадает в стартовый чанк, но `hydrate()` в такой сборке не работает: вызов бросает ошибку «Сборка собрана с hydrate:false — гидрация недоступна». Используй только для mount-only приложений.

`mvvm` управляет строгой проверкой view. `"error"` (по умолчанию) валит сборку, если во view есть локальное состояние, логика или side effects; `"warn"` выводит предупреждения; `"allow"` возвращает прежнее поведение, например для бенчмарков. Проверка выполняется только компилятором. `mvvm: "allow"` не отключает view/VM-рантайм — для этого есть `view: false`.

## Версионирование

Проект в стадии `0.x`: ломающее изменение публичного API или новая функциональность → вторая цифра, исправления/производительность/рефакторинг → третья (`0.6.0` → `0.6.1`). Все пакеты и `Cargo.toml` версионируются синхронно. Подробности и шаги релиза — [docs/releasing.md](./docs/releasing.md).

## Бенчмарки

`pnpm bench` сравнивает рантайм с SolidJS 1.9.18 в jsdom: примитивы реактивности и keyed-список (`For` против `mapArray`). Каждый замер — лучший результат из трёх прогонов tinybench (500 мс на задачу), Intel Core i5-10400, Node.js 26. Значения в таблице ниже — исторические ориентиры (0.7.x): актуальные числа пересоберёт `pnpm bench` на вашей машине.

| Сценарий | silent ops/s | solid ops/s | silent/solid |
| --- | ---: | ---: | ---: |
| signal: 10k writes | 359 | 298 | 1.20x |
| signal: 10k batched writes | 7 622 | 4 220 | 1.81x |
| memo chain: 5k writes | 200 | 162 | 1.23x |
| deep reactive: 10k path writes | 119 | 85 | 1.40x |
| effect → textContent: 10k updates | 193 | 175 | 1.10x |
| keyed list: create 1000 rows | 73 | 290 | 0.25x |
| keyed list: append 100 rows | 989 | 2 013 | 0.49x |
| keyed list: reorder 1000 rows | 1 396 | 1 170 | 1.19x |

Примитивы быстрее Solid на 10–40%, batched writes — в 1.8 раза быстрее. Разрыв в `For` остаётся на создании и добавлении — стоимость отдельного реактивного владельца и якоря на элемент; перестановки уже быстрее Solid. Цифры зависят от машины — сравнивайте только свой прогон.

`pnpm bench:ssr` измеряет `renderToString`, `pnpm bench:hydrate` — гидрацию в jsdom, `pnpm bench:browser` — в Chromium, `pnpm bench:vm` — на одном изолированном vCPU. Актуальные ориентиры (Node.js 26, Chromium; методика и история замеров — [docs/performance-todo.md](./docs/performance-todo.md)):

| Сценарий | Результат | Относительно Solid |
| --- | ---: | ---: |
| Гидрация, Chromium (20 строк) | ~20 200 ops/s, p50 0.040 мс | 0.69x |
| Гидрация, jsdom (20 строк) | 1 551 ops/s | 0.66x |
| SSR: `renderToString` (20 элементов) | 84 323 ops/s | 0.71x |
| Стартовый JS: mount-only (`view: false`, `hydrate: false`) | 35.3 KB / 12.1 KB gzip | — |
| Стартовый JS: default (`silent+vm`) | 42.6 KB / 14.7 KB gzip | — |

`pnpm bench:vm` поднимает `vng` (virtme-ng) с одним vCPU, закреплённым за изолированным ядром хоста (cgroup v2 cpuset-партиция), и внутри VM запускает ту же команду в собственном cgroup. Абсолютные числа зависят от фоновой нагрузки хоста (память, I/O, частота), поэтому сравнивать можно только прогоны подряд; на одном ядре разрыв больше, потому что маркирующий GC конкурирует с главным потоком за одно ядро, а Silent аллоцирует заметно больше Solid.

Гидрация Silent адоптирует серверную разметку по сгенерированному плану без материализации клиентского дерева: статические узлы не клонируются, эффекты привязываются к существующим узлам. Solid привязывается к готовым узлам по `data-hk`; у Silent карта адоптации (пути дыр и атрибутов) приходит из компилятора. Разбор SSR-разметки у Silent дороже (больше маркеров) и в ops/s не входит.

`pnpm bench:build` собирает одинаковые Vite-приложения на Silent и Solid (3 cold + 3 warm прогона):

| Приложение | cold, ms | warm, ms |
| --- | ---: | ---: |
| Silent | 65 | 43 |
| Solid | 124 | 31 |

Стартовый JS default-режима включает lazy-чанк `component-view`, который загружается только при наличии ViewModel. При `view: false` lazy-чанк и `vite/preload-helper` не генерируются. Абсолютные числа зависят от машины — сравнивайте только свой прогон.

Строковый SSR-режим в компиляторе уже есть: `renderToString` собирает строку без jsdom/linkedom, а серверные `For`/`Index` не создают мини-DOM на элемент. Остаточный разрыв с Solid (0.71x) связан с мини-DOM для оставшихся веток и стоимостью сборки списков, а не с отсутствием строкового режима. Сборка Silent быстрее, но стартовый бандл больше из-за рантайма reactivity/DI/core.

## Ограничения

- Синхронные компоненты без ViewModel допускаются, но во view разрешена только логика отображения: состояние и side effects живут в VM (или в классах).
- Интерфейс в DI должен иметь ровно одну реализацию в индексе; иначе используйте явный `bind`.
- Сложные re-export и generic-типы в DI требуют ручной привязки.
- HMR рантайма самого фреймворка выполняет полную перезагрузку.

Серверный стек (Rust-крейты `silent-*`), статус на 2026-12-15 — подробности в [`docs/server/architecture.md`](./docs/server/architecture.md) и [`docs/todo.md`](./docs/todo.md):

- TLS: поддерживается только TLS 1.3 (rustls); TLS 1.2 не является целью. Session tickets и resumption для TCP-TLS реализованы (2026-12-15, stateful): серверное хранилище настраивается (`session_storage` с внешним `StoresServerSessions`, `session_cache_capacity`, `tls13_tickets`/`disable_tickets`), на клиенте — `with_session_store`/`disable_resumption`, факт повтора виден через `handshake_kind`. Проверка отзыва реализована для CRL (2026-12-15): политика `RevocationPolicy` по умолчанию `Unchecked`, `RequireCrl` проверяет цепочку через верификаторы rustls на базе webpki (клиентские сертификаты при mTLS на сервере, сертификат сервера на клиенте), списки подаются через `CrlStore`/`MemoryCrlStore` (`with_crls`/`with_crls_pem`/`crl_store`/`load_crls_pem`) и обновляются на каждый handshake. OCSP по-прежнему не реализован — это зафиксированная политика отказа (`RequireOcsp` отклоняется ошибкой конфигурации); delta/indirect CRL и загрузка CRL по сети вне объёма. Подробности: [`docs/server/tls-revocation.md`](./docs/server/tls-revocation.md).
- WebTransport: только over HTTP/3, базовая ревизия `draft-ietf-webtrans-http3-17`. Flow control по draft-17 (`SETTINGS_WT_INITIAL_MAX_*`, кредиты `WT_MAX_DATA`/`WT_MAX_STREAMS`, blocked-капсулы), `reset_stream_at` и серверный push API (uni-streams и datagrams из приложения, асинхронные хендлеры) реализованы (2026-12-15). Не закрыто: interop-прогон с Chromium, `webtransport-go`, `quic-go` и WPT-сценариями — харнес (`scripts/webtransport-interop.mjs` и секция WebTransport в `scripts/server-conformance.sh`) добавлен, но с внешними инструментами и доверенным CA в CI не выполнялся.
- Производительность (M10): цели не закрыты. Последняя серия 2026-12-15 (общая шумная машина, 4 CPU сервер / 4 CPU клиент, wrk, 64 keep-alive, 5 прогонов, `crates/silent-bench/target/bench-final-m10/report.md`): 626 586 RPS против 486 273 у hyper/tokio — 1.29× вместо цели ≥ 1.5×; p50 лучше (66 µs против 124 µs); p99 нестабилен и на этой серии хуже ориентира (медиана 1710 µs против 236 µs, лучший прогон 262 µs); RSS 4.58 MB против 4.62 MB — цель ≤ 0.5× не выполнена (раньше в README память считалась закрытой). Нулевой уровень аллокаций на keep-alive path подтверждён тестом `crates/silent-httpd/tests/zero_alloc.rs`.
- WebTransport interop и заморозка публичного API серверных крейтов (semver) остаются открытыми; WebSocket поддерживается только RFC 6455 поверх HTTP/1.1 `Upgrade` (RFC 8441 — не-цель).

## Документация

- [С чего начать](./docs/getting-started.md)
- [SSR и деплой](./docs/guides/ssr.md)
- [Формы и SSR](./docs/guides/forms.md)
- [Гидрация](./docs/guides/hydration.md)
- [Dependency Injection](./docs/guides/di.md)
- [Роутер](./docs/guides/router.md)
- [Миграция с SolidJS](./docs/guides/migration-from-solid.md)
- [Справочник API](./docs/api/index.md)
- [Протокол](./docs/protocol.md)
- Примеры: [`examples/counter`](./examples/counter) (счётчик, ViewModel, DI, списки и HMR), [`examples/todo`](./examples/todo) (задачи: VM + DI-хранилище, keyed-список, фильтры, localStorage), [`examples/router`](./examples/router) (роутер: route-классы, typed query, lazy-маршруты, prefetch и DI), [`examples/forms`](./examples/forms) (формы: вложенная форма адреса, метаданные полей, серверная ошибка и асинхронная готовность) и [`examples/ssr-counter`](./examples/ssr-counter) (SSR и гидрация)

## Разработка

```bash
pnpm install
pnpm build:native
pnpm build
pnpm test
pnpm typecheck
pnpm api:check
pnpm version:check
pnpm pack:check
pnpm dev
pnpm bench
pnpm bench:ssr
pnpm bench:hydrate
pnpm bench:browser
pnpm bench:vm
pnpm bench:alloc
pnpm bench:validation
pnpm bench:validation-build
pnpm bench:protocol
pnpm published:check
pnpm consumer:check
pnpm test:e2e
pnpm test:ssr
pnpm test:ssr-pool
pnpm install:check
pnpm deprecate:legacy --dry-run
```

## Релиз

Все пакеты `@ivlev-dev/silent-*` версионируются синхронно (сейчас `0.14.0`). Внутренние зависимости записаны диапазоном `>=0.14.0 <0.15.0`. Правила и пошаговый процесс — [docs/releasing.md](./docs/releasing.md). Релиз запускается тегом:

```bash
git tag v0.14.0
git push origin v0.14.0
```

GitHub Actions `Release` соберёт нативные бинарники под Linux/Windows, прогонит тесты, проверит совпадение тега и версий, соберёт пакеты и опубликует их в npm. Для публикации нужен секрет репозитория `NPM_TOKEN`. Локальная проверка установки из tarball'ов — `pnpm install:check`.
