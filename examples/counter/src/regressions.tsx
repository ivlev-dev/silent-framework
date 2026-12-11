import { For, Show } from "@ivlev-dev/silent-core";
import type { RegressionsVM } from "./regressions.vm";

function Greeting(props: { name: string }) {
  const { name } = props;
  return <span class="greeting">{name}</span>;
}

export function Regressions(this: { vm: RegressionsVM }) {
  return (
    <main class="regressions">
      <svg class="dynamic-svg">
        <For each={[1]}>
          {() => <path class="icon-path" d="M0 0h8" />}
        </For>
      </svg>

      <svg class="mapped-svg">
        {[1, 2].map((value) => (
          <circle class="mapped-circle" key={value} r={String(value)} />
        ))}
      </svg>

      <style>{`.probe-style { color: rgb(1, 2, 3); }`}</style>
      <p class="probe-style">style</p>

      <Show when={this.vm.open}>
        <input
          class="show-input"
          value={this.vm.text}
          onInput={(event) =>
            this.vm.setText((event.currentTarget as HTMLInputElement).value)
          }
        />
      </Show>

      <button class="tick" onClick={() => this.vm.tick()}>
        tick
      </button>
      <span class="other">{this.vm.other}</span>

      <select
        class="native-select"
        value={this.vm.selected}
        onChange={(event) =>
          this.vm.setSelected((event.currentTarget as HTMLSelectElement).value)
        }
      >
        <option value="a">A</option>
        <option value="b">B</option>
        <option value="c">C</option>
      </select>

      <Greeting name={this.vm.name} />
      <button class="rename" onClick={() => this.vm.setName("Bob")}>
        rename
      </button>
    </main>
  );
}
