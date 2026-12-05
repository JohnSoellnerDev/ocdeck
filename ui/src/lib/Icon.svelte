<script module lang="ts">
  // Schlichte Linien-Icons im 24er-Raster. Jedes Icon ist eine Liste von Pfaden.
  const ICONS = {
    search: ['M11 4a7 7 0 1 0 0 14a7 7 0 0 0 0-14z', 'M20 20l-3.6-3.6'],
    plus: ['M12 5v14', 'M5 12h14'],
    x: ['M6 6l12 12', 'M18 6L6 18'],
    more: ['M5 12h.01', 'M12 12h.01', 'M19 12h.01'],
    chevron: ['M6 9l6 6l6-6'],
    arrow: ['M5 12h14', 'M13 6l6 6l-6 6'],
    copy: [
      'M9 9h10a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H9a1 1 0 0 1-1-1V10a1 1 0 0 1 1-1z',
      'M5 15H4a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1h10a1 1 0 0 1 1 1v1',
    ],
    external: ['M14 4h6v6', 'M20 4l-9 9', 'M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5'],
    pencil: ['M4 20h4L19 9l-4-4L4 16z', 'M13.5 6.5l4 4'],
    trash: ['M4 7h16', 'M9 7V4h6v3', 'M6.5 7l1 13h9l1-13'],
    layers: ['M12 3l9 5l-9 5l-9-5z', 'M3 13l9 5l9-5'],
    star: ['M12 3.6l2.6 5.2l5.8.9l-4.2 4.1l1 5.7L12 16.8l-5.2 2.7l1-5.7l-4.2-4.1l5.8-.9z'],
    terminal: ['M5 8l4 4l-4 4', 'M12 16h7'],
    laptop: ['M5.5 6.5a1 1 0 0 1 1-1h11a1 1 0 0 1 1 1V15h-13z', 'M3 18.5h18'],
    refresh: ['M20 11a8 8 0 0 0-14.5-4L4 8.5', 'M4 4v4.5h4.5', 'M4 13a8 8 0 0 0 14.5 4l1.5-1.5', 'M20 20v-4.5h-4.5'],
    check: ['M5 12.5l4.5 4.5L19 7.5'],
    info: ['M12 3.5a8.5 8.5 0 1 0 0 17a8.5 8.5 0 0 0 0-17z', 'M12 11v5', 'M12 7.8h.01'],
    warn: ['M10.3 4.6a2 2 0 0 1 3.4 0l7 12.2a2 2 0 0 1-1.7 3H5a2 2 0 0 1-1.7-3z', 'M12 10v3.5', 'M12 16.6h.01'],
    list: ['M9 6h11', 'M9 12h11', 'M9 18h11', 'M4.5 6h.01', 'M4.5 12h.01', 'M4.5 18h.01'],
    minus: ['M5 12h14'],
    lock: ['M7 11V8a5 5 0 0 1 10 0v3', 'M6 11h12v9H6z'],
    eye: ['M2.5 12s3.5-6.5 9.5-6.5s9.5 6.5 9.5 6.5s-3.5 6.5-9.5 6.5S2.5 12 2.5 12z', 'M12 9.5a2.5 2.5 0 1 0 0 5a2.5 2.5 0 0 0 0-5z'],
    sliders: ['M4 7h9', 'M17 7h3', 'M4 17h3', 'M11 17h9', 'M15 5a2 2 0 1 0 0 4a2 2 0 0 0 0-4z', 'M9 15a2 2 0 1 0 0 4a2 2 0 0 0 0-4z'],
    down: ['M12 5v14', 'M6 13l6 6l6-6'],
    up: ['M12 19V5', 'M6 11l6-6l6 6'],
    share: ['M12 15V4', 'M7.5 8.5L12 4l4.5 4.5', 'M5 13v6a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-6'],
    import: ['M12 4v11', 'M7.5 10.5L12 15l4.5-4.5', 'M5 13v6a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-6'],
    folder: ['M3.5 6.5a1.5 1.5 0 0 1 1.5-1.5h4.2l2 2.2H19a1.5 1.5 0 0 1 1.5 1.5v9.3a1.5 1.5 0 0 1-1.5 1.5H5a1.5 1.5 0 0 1-1.5-1.5z'],
    file: ['M6 3.5h8l4 4v13H6z', 'M14 3.5v4h4'],
    link: ['M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1', 'M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1'],
    bug: [
      'M8 10a4 4 0 0 1 8 0v4a4 4 0 0 1-8 0z',
      'M12 10v8',
      'M10 5.5l1 1.5',
      'M14 5.5l-1 1.5',
      'M4 12h4',
      'M16 12h4',
      'M5 7.5l3 2',
      'M19 7.5l-3 2',
      'M5 17l3-1.5',
      'M19 17l-3-1.5',
    ],
    levels: ['M4 6h16', 'M4 12h11', 'M4 18h6'],
    folderplus: ['M3.5 6.5a1.5 1.5 0 0 1 1.5-1.5h4.2l2 2.2H19a1.5 1.5 0 0 1 1.5 1.5v9.3a1.5 1.5 0 0 1-1.5 1.5H5a1.5 1.5 0 0 1-1.5-1.5z', 'M12 10.5v6', 'M9 13.5h6'],
  } as const;

  export type IconName = keyof typeof ICONS;
</script>

<script lang="ts">
  let { name, size = 16 }: { name: IconName; size?: number } = $props();
</script>

<!-- „more“ sind drei Punkte; ein Punkt ist so groß wie die Strichstärke. -->
<svg
  width={size}
  height={size}
  viewBox="0 0 24 24"
  fill="none"
  stroke="currentColor"
  stroke-width={name === 'more' ? 3 : 1.8}
  stroke-linecap="round"
  stroke-linejoin="round"
  aria-hidden="true"
>
  {#each ICONS[name] as d (d)}<path {d} />{/each}
</svg>
