use silent_transform::{transform, Index};

fn compile(source: &str, options: &str) -> Result<String, String> {
    let index_json = serde_json::to_string(&Index::default()).unwrap();
    transform(source, "/proj/src/view.tsx", options, &index_json)
}

fn code(result: &str) -> String {
    let value: serde_json::Value = serde_json::from_str(result).unwrap();
    value["code"].as_str().unwrap().to_string()
}

fn diagnostics(result: &str) -> Vec<String> {
    let value: serde_json::Value = serde_json::from_str(result).unwrap();
    value["diagnostics"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn assert_error(source: &str, fragment: &str) {
    let error = compile(source, r#"{"mvvm":"error"}"#).unwrap_err();
    assert!(
        error.contains(fragment),
        "ожидалась ошибка {fragment:?}, получено: {error}"
    );
}

#[test]
fn view_without_vm_is_allowed() {
    let result = compile(
        r#"function Header(props: { title: string }) {
  return <h1>{props.title}</h1>;
}"#,
        r#"{"mvvm":"error"}"#,
    )
    .unwrap();
    let code = code(&result);
    assert!(code.contains("function Header"), "{code}");
}

#[test]
fn view_with_vm_is_allowed() {
    let result = compile(
        r#"class CounterVM {
  count = 0;
}

function Counter(this: { vm: CounterVM }) {
  return <span>{this.vm.count}</span>;
}"#,
        r#"{"mvvm":"error"}"#,
    )
    .unwrap();
    let code = code(&result);
    assert!(code.contains("Symbol.for(\"silent.view\")"), "{code}");
}

#[test]
fn conditional_render_is_allowed() {
    let result = compile(
        r#"function Header(props: { title: string; dark: boolean }) {
  const title = props.title;
  if (props.dark) {
    return <div class="dark">{title}</div>;
  }
  return <div>{title}</div>;
}"#,
        r#"{"mvvm":"error"}"#,
    )
    .unwrap();
    let code = code(&result);
    assert!(code.contains("function Header"), "{code}");
}

#[test]
fn callback_accessor_calls_are_allowed() {
    let result = compile(
        r#"function View(props: { items: number[] }) {
  return (
    <section>
      <For each={props.items}>
        {(item, index) => <span>{index()}:{item}</span>}
      </For>
      <Index each={props.items}>
        {(value) => <span>{value()}</span>}
      </Index>
    </section>
  );
}"#,
        r#"{"mvvm":"error"}"#,
    )
    .unwrap();
    let code = code(&result);
    assert!(code.contains("function View"), "{code}");
}

#[test]
fn array_literal_map_in_view_is_allowed() {
    let result = compile(
        r#"function View() {
  return <ul>{[1, 2].map((value) => <li>{String(value)}</li>)}</ul>;
}"#,
        r#"{"mvvm":"error"}"#,
    )
    .unwrap();
    let code = code(&result);
    assert!(code.contains("function View"), "{code}");
}

#[test]
fn event_handler_delegating_to_vm_is_allowed() {
    let result = compile(
        r#"class CounterVM {
  count = 0;
  increment(): void {}
}

function Counter(this: { vm: CounterVM }) {
  return (
    <button onClick={() => this.vm.increment()}>
      {this.vm.count}
    </button>
  );
}"#,
        r#"{"mvvm":"error"}"#,
    )
    .unwrap();
    let code = code(&result);
    assert!(code.contains("function Counter"), "{code}");
}

#[test]
fn reactive_state_in_view_is_error() {
    assert_error(
        r#"import { createSignal } from "@ivlev-dev/silent-core";

function Counter() {
  const [count] = createSignal(0);
  return <span>{count()}</span>;
}"#,
        "реактивный примитив createSignal",
    );
}

#[test]
fn aliased_reactive_state_in_view_is_error() {
    assert_error(
        r#"import { createSignal as cs } from "@ivlev-dev/silent-core";

function Counter() {
  const [count] = cs(0);
  return <span>{count()}</span>;
}"#,
        "реактивный примитив cs",
    );
}

#[test]
fn reactive_state_in_class_is_allowed() {
    let result = compile(
        r#"import { createSignal } from "@ivlev-dev/silent-core";

class CounterVM {
  readonly state = createSignal(0);
}"#,
        r#"{"mvvm":"error"}"#,
    )
    .unwrap();
    let code = code(&result);
    assert!(code.contains("class CounterVM"), "{code}");
}

#[test]
fn local_function_in_view_is_error() {
    assert_error(
        r#"function View() {
  const tick = () => {};
  return <button onClick={tick}>x</button>;
}"#,
        "локальные функции во view",
    );
}

#[test]
fn assignment_in_view_is_error() {
    assert_error(
        r#"class ViewModel {
  count = 0;
}

function View(this: { vm: ViewModel }) {
  return <button onClick={() => { this.vm.count = 1; }}>x</button>;
}"#,
        "присваивания во view",
    );
}

#[test]
fn external_service_call_in_view_is_error() {
    assert_error(
        r#"const api = { load: (): number => 1 };

function View() {
  return <div>{api.load()}</div>;
}"#,
        "вызов метода во view",
    );
}

#[test]
fn optional_external_service_call_in_view_is_error() {
    assert_error(
        r#"const api = { load: (): number => 1 };

function View() {
  return <div>{api?.load()}</div>;
}"#,
        "вызов метода во view",
    );
}

#[test]
fn free_helper_in_view_module_is_error() {
    assert_error(
        r#"function View() {
  return <div/>;
}

function helper(): number {
  return 1;
}"#,
        "свободная функция helper",
    );
}

#[test]
fn free_helper_without_views_is_allowed() {
    let result = compile(
        r#"function helper(): number {
  return 1;
}"#,
        r#"{"mvvm":"error"}"#,
    )
    .unwrap();
    let code = code(&result);
    assert!(code.contains("function helper"), "{code}");
}

#[test]
fn hook_function_is_error() {
    assert_error(
        r#"function useCounter(): number {
  return 1;
}"#,
        "хук useCounter",
    );
}

#[test]
fn hook_import_is_error() {
    assert_error(
        r#"import { useId } from "@ivlev-dev/silent-core";

function View() {
  return <div id={useId()}/>;
}"#,
        "хук useId",
    );
}

#[test]
fn async_view_is_error() {
    assert_error(
        r#"async function View() {
  return <div/>;
}"#,
        "должен быть синхронной функцией",
    );
}

#[test]
fn global_side_effect_in_view_is_error() {
    assert_error(
        r#"function View() {
  return <div>{console.log("x")}</div>;
}"#,
        "console",
    );
}

#[test]
fn allow_mode_disables_mvvm_rules() {
    let result = compile(
        r#"import { createSignal } from "@ivlev-dev/silent-core";

function Counter() {
  const [count] = createSignal(0);
  return <span>{count()}</span>;
}"#,
        r#"{"mvvm":"allow"}"#,
    )
    .unwrap();
    let code = code(&result);
    assert!(code.contains("function Counter"), "{code}");
}

#[test]
fn warn_mode_returns_diagnostics() {
    let result = compile(
        r#"function View() {
  const tick = () => {};
  return <button onClick={tick}>x</button>;
}"#,
        r#"{"mvvm":"warn"}"#,
    )
    .unwrap();
    let diagnostics = diagnostics(&result);
    assert!(
        diagnostics
            .iter()
            .any(|item| item.starts_with("MVVM:") && item.contains("локальные функции")),
        "нет MVVM-диагностики: {diagnostics:?}"
    );
}

#[test]
fn typescript_module_without_views_is_not_checked() {
    let result = compile(
        r#"import { createSignal } from "@ivlev-dev/silent-core";

const [count] = createSignal(0);
export const value = count;
"#,
        r#"{"mvvm":"allow"}"#,
    )
    .unwrap();
    let code = code(&result);
    assert!(code.contains("createSignal"), "{code}");
}
