/* eslint-disable @typescript-eslint/no-explicit-any, @typescript-eslint/no-empty-object-type -- the standard Vue SFC shim, and Leaflet has no types */
declare module '*.vue' {
  import type { DefineComponent } from 'vue';
  const component: DefineComponent<{}, {}, any>;
  export default component;
}

// Leaflet 1.9 ships no types (and only `leaflet` is a dependency): MapView.vue
// is its one user.
declare module 'leaflet' {
  const L: any;
  export = L;
}

/** echarts-gl ships no types; it is only imported for its side effect (3D series). */
declare module 'echarts-gl';
