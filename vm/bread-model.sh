#!/bin/busybox sh
# Stands in for leaven's bread-model in the VM: a BI 40X, without its EEPROM.
if [ "$1" = --cell-type ]; then echo KGS_HV513; else echo _HWBI40; fi
