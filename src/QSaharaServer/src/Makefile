# make           Windows (w64devkit gcc): QSaharaServer.exe     Linux: ks
# make clean

CC ?= cc
OBJECTS = kickstart.o comm.o sahara_protocol.o kickstart_log.o kickstart_utils.o external_utils.o

ifeq ($(OS),Windows_NT)
# Windows: WINDOWSPC code (no termios.h), gnu11 for 'typedef int bool', -fcommon for LOG_LEVEL in the headers
CFLAGS = -O2 -std=gnu11 -fcommon -w -D WINDOWSPC
LDFLAGS = -s -static
OBJECTS += windows_utils.o
MAIN = QSaharaServer.exe
else
CFLAGS = -Wall -D LINUXPC
#Some Linux distros require added libraries
#LIBS = -lrt -lpthread
MAIN = ks
endif

all: $(MAIN)

$(MAIN): $(OBJECTS)
	$(CC) $(LDFLAGS) $(OBJECTS) -o $@ $(LIBS)

clean:
	rm -f $(OBJECTS) windows_utils.o QSaharaServer.exe ks
