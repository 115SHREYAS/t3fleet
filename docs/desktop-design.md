# Desktop design

Use a sign-in user's tray utility as the reference point. A list of machines and a selected machine's details keep decisions close to the relevant computer. Separate power, caller-reported T3 history, and setup evidence.

```text
Fleet mark   Machines   Projects   Activity        Pause    Settings
-------------------------------------------------------------------
Machines       +       build-box                     Edit setup
[build-box    ]      Power         T3 last seen         Setup
 boat                  Project mappings                 Add mapping
                       Requests and approval
```

A three-column health dashboard obscured the difference between provider state and T3 access. The revised design keeps stable left alignment, shows the selected machine on a violet rail, and places setup actions in the right pane. Narrow windows stack the two panes.

Use ink #242234, paper #ffffff, lilac #f2effb, violet #6145b8, amber #9e510c and sea #107464. Segoe UI Variable handles labels and explanatory text. Cascadia Mono or Consolas preserves exact identifiers. Reserve the sunrise mark for identity. Avoid charts for a registry that starts with no observations. Use plain language for disabled states. Show focus rings and make no transition essential to understanding state.
