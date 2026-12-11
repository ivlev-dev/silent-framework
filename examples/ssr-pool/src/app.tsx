import { Head, Suspense } from "@ivlev-dev/silent-core";
import type { AppVM, RenderArgs } from "./app.vm";
import { Counter } from "./counter";
import { PanelFallback } from "./slow-panel";

/**
 * Синхронная оболочка: Head срабатывает до асинхронного резолва AppVM,
 * поэтому title попадает уже в shell-head, а не только в final.
 */
export function Page(props: RenderArgs) {
  Head({ title: props.title });
  return (
    <App
      title={props.title}
      delayMs={props.delayMs}
      late={props.late}
      fail={props.fail}
      req={props.req}
    />
  );
}

export function App(this: { vm: AppVM }, props: RenderArgs) {
  const Panel = this.vm.Panel;
  return (
    <main class="app">
      <header class="topbar">
        <h1>{this.vm.title}</h1>
        <p class="shell-req" data-req={this.vm.req}>
          req="{this.vm.req}"
        </p>
      </header>
      <p class="caption">
        Shell отдаётся сразу, панель приходит патчем после задержки.
      </p>
      <Counter />
      <button type="button" class="clicks" onClick={() => this.vm.increment()}>
        Клики: {this.vm.clicks}
      </button>
      <Suspense fallback={<PanelFallback req={this.vm.req} />}>
        <Panel req={this.vm.req} title={this.vm.title} late={this.vm.late} />
      </Suspense>
    </main>
  );
}
