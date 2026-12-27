# Windows packaged launcher and console ownership

Rune ships as `neoism.exe`. Validate the packaged launcher with `scripts/windows-bundle.py`: PE subsystem 2 is GUI; subsystem 3 is console. Check service provenance against the fresh release outputs, not an older installed daemon. See [Rune platform builds](../scripts/windows-validation.md).

A GUI subsystem prevents an initial Explorer console but does not suppress independently launched console children. Check `CREATE_NO_WINDOW` at service creation, not after a window appears. Windows ignores it with `DETACHED_PROCESS` or `CREATE_NEW_CONSOLE`. Keep interactive PTY/ConPTY launches separate.

The reported Host Server `neoism-fast-daemon-*` association-401 error concerns authentication with the shared Agent, not evidence that this process allocated a console. Current Fast-host spawn already suppresses console creation. Identify the installed launcher's PE subsystem and the visible console's owning process/command line on real Windows before attributing that symptom to another subprocess. No Windows runtime observation was available for this change.

Reference: [Microsoft process creation flags](https://learn.microsoft.com/en-us/windows/win32/procthread/process-creation-flags).