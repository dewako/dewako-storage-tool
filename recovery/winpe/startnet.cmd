@echo off
rem Dewako Storage Suite {{VERSION}} - recovery environment start-up.
rem Nothing here starts a disk operation: the launcher only shows what can be done.
title Dewako Storage Suite {{VERSION}} - recovery console
wpeinit -unattend:X:\DewakoSuite\Unattend.xml
set PATH=%PATH%;X:\DewakoSuite
set DEWAKO_DEBUG={{DEBUG}}
cd /d X:\DewakoSuite
start "" X:\DewakoSuite\DewakoLauncher.exe
cls
echo.
echo  Dewako Storage Suite {{VERSION}} - recovery environment
echo  -------------------------------------------------------
echo  The Dewako desktop opens in its own window. If it does not, this console is the
echo  recovery path:
echo.
echo    DewakoLauncher                    open the Dewako desktop again
echo    dsb disks                         list disks
echo    dsb allow-writing N               disks start write-protected: allow writing to disk N
echo    dsb info  ARCHIVE.dsb             show an archive (asks for its password)
echo    dsb verify ARCHIVE.dsb --chunks   check every chunk
echo    dsb restore ARCHIVE.dsb --disk N  restore to disk N (asks you to type a confirmation)
echo    dsb backup --disk N --to F:\x.dsb back up disk N offline
echo    dsb resume                        continue an interrupted backup or restore
echo.
echo  X: is a RAM disk: everything on it is lost at restart. Logs and journals go to the
echo  folder chosen in the launcher; in this console set it first, for example:
echo    set DEWAKO_DATA_DIR=F:\DewakoSuite
echo.
echo  Type "wpeutil reboot" to restart, "wpeutil shutdown" to turn off.
echo.
