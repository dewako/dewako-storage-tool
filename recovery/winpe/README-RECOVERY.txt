Dewako Storage Suite - recovery environment (WinPE x64)
=======================================================

The Dewako desktop starts by itself. Nothing is changed on any disk until you choose an
operation, pick its target and accept the warning that says what will be lost.

FIRST: choose a log folder
  X: is a RAM disk and is emptied at every restart. Pick a real disk in "Log folder" and
  press Use. Logs (logs\dewako-DATE.jsonl) and the journals of clones, partition changes,
  backups and restores are kept there, so an interrupted operation can be checked and
  continued after a restart. Clones, partition changes, backups and restores refuse to
  start until a folder is chosen. Passwords and recovery keys are never logged.

Storage
  Open Dewako Storage Suite   disks, backup, restore, clone, partitions, deleted
                              files, interrupted jobs, About
  Storage console (dsb)       DSB backup, verify and restore from the command line
  Load storage driver         loads an .inf now (drvload), e.g. Intel RST/VMD, RAID
  Unlock BitLocker volume     manage-bde with a recovery password or password
  Command prompt              the WinPE console

Hardware Diagnostics
  Screen, Keyboard, Battery and Sound tests. Each shows SUPPORTED, NOT SUPPORTED or
  DRIVER UNAVAILABLE before it starts; NOT SUPPORTED means WinPE lacks what the tool needs
  (for example the audio stack), and says nothing about the hardware.
  PC Info                     processor, memory, graphics, motherboard, drives and every
                              PCI and USB device, with a report to save. Save it to a real
                              disk: X: is emptied at every restart.

Restart / Shut down
  Use the buttons, or type "wpeutil reboot" / "wpeutil shutdown".
