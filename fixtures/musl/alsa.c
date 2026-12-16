// The ALSA devices of the kernel, spoken to directly: the mixer, playing with read/write and
// with mmap (ring, status and control pages), an underrun, recording, one opener per substream,
// linked streams, rewinding, a descriptor sent to another process, the timer, and what /dev, /sys
// and /proc show of the card. Run with
// ELFO_AUDIO_TEST, which makes the devices of Windows made-up ones.
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <sound/asound.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/wait.h>
#include <unistd.h>

#define RATE 48000
#define PERIOD 480
#define BUFFER 4800

static void fail(const char *what) {
  printf("failed: %s (errno %d)\n", what, errno);
  exit(1);
}

#define CHECK(x)                                                               \
  do {                                                                         \
    if (!(x))                                                                  \
      fail(#x);                                                                \
  } while (0)

static void any(struct snd_pcm_hw_params *p) {
  memset(p, 0, sizeof *p);
  for (int k = 0; k <= SNDRV_PCM_HW_PARAM_LAST_MASK -
                           SNDRV_PCM_HW_PARAM_FIRST_MASK; k++)
    memset(&p->masks[k], 0xff, sizeof p->masks[k]);
  for (int k = 0; k <= SNDRV_PCM_HW_PARAM_LAST_INTERVAL -
                           SNDRV_PCM_HW_PARAM_FIRST_INTERVAL; k++)
    p->intervals[k].max = ~0u;
  p->rmask = ~0u;
}

static void only(struct snd_pcm_hw_params *p, int param, unsigned value) {
  struct snd_mask *m = &p->masks[param - SNDRV_PCM_HW_PARAM_FIRST_MASK];
  memset(m, 0, sizeof *m);
  m->bits[value / 32] = 1u << (value % 32);
}

static void exactly(struct snd_pcm_hw_params *p, int param, unsigned value) {
  struct snd_interval *i = &p->intervals[param - SNDRV_PCM_HW_PARAM_FIRST_INTERVAL];
  i->min = i->max = value;
  i->integer = 1;
}

// S16 stereo at 48 kHz, ten periods of 10 ms.
static int open_pcm(const char *path, int access) {
  int fd = open(path, O_RDWR);
  CHECK(fd >= 0);
  struct snd_pcm_hw_params p;
  any(&p);
  only(&p, SNDRV_PCM_HW_PARAM_ACCESS, access);
  only(&p, SNDRV_PCM_HW_PARAM_FORMAT, SNDRV_PCM_FORMAT_S16_LE);
  exactly(&p, SNDRV_PCM_HW_PARAM_CHANNELS, 2);
  exactly(&p, SNDRV_PCM_HW_PARAM_RATE, RATE);
  exactly(&p, SNDRV_PCM_HW_PARAM_PERIOD_SIZE, PERIOD);
  exactly(&p, SNDRV_PCM_HW_PARAM_BUFFER_SIZE, BUFFER);
  CHECK(ioctl(fd, SNDRV_PCM_IOCTL_HW_PARAMS, &p) == 0);
  CHECK(ioctl(fd, SNDRV_PCM_IOCTL_PREPARE) == 0);
  return fd;
}

static void start_at(int fd, unsigned long threshold) {
  struct snd_pcm_sw_params s = {0};
  s.avail_min = PERIOD;
  s.period_step = 1;
  s.start_threshold = threshold;
  s.stop_threshold = BUFFER;
  CHECK(ioctl(fd, SNDRV_PCM_IOCTL_SW_PARAMS, &s) == 0);
}

static int state_of(int fd) {
  struct snd_pcm_status s;
  CHECK(ioctl(fd, SNDRV_PCM_IOCTL_STATUS, &s) == 0);
  return s.state;
}

static void mixer(void) {
  int fd = open("/dev/snd/controlC0", O_RDWR | O_NONBLOCK);
  CHECK(fd >= 0);
  struct snd_ctl_card_info card;
  CHECK(ioctl(fd, SNDRV_CTL_IOCTL_CARD_INFO, &card) == 0);
  printf("card %s %s\n", card.id, card.driver);
  struct snd_ctl_elem_id ids[8];
  struct snd_ctl_elem_list list = {.space = 8, .pids = ids};
  CHECK(ioctl(fd, SNDRV_CTL_IOCTL_ELEM_LIST, &list) == 0);
  printf("elements %u %s\n", list.count, ids[1].name);
  int subscribe = 1;
  CHECK(ioctl(fd, SNDRV_CTL_IOCTL_SUBSCRIBE_EVENTS, &subscribe) == 0);
  struct snd_ctl_elem_info info = {.id = ids[1]};
  CHECK(ioctl(fd, SNDRV_CTL_IOCTL_ELEM_INFO, &info) == 0);
  struct snd_ctl_elem_value v = {.id = ids[1]};
  CHECK(ioctl(fd, SNDRV_CTL_IOCTL_ELEM_READ, &v) == 0);
  printf("volume %ld of %ld\n", v.value.integer.value[0],
         info.value.integer.max);
  v.value.integer.value[0] = v.value.integer.value[1] = 30;
  CHECK(ioctl(fd, SNDRV_CTL_IOCTL_ELEM_WRITE, &v) == 1);
  struct pollfd p = {fd, POLLIN, 0};
  CHECK(poll(&p, 1, 2000) == 1);
  struct snd_ctl_event event;
  CHECK(read(fd, &event, sizeof event) == sizeof event);
  memset(&v.value, 0, sizeof v.value);
  CHECK(ioctl(fd, SNDRV_CTL_IOCTL_ELEM_READ, &v) == 0);
  printf("now %ld, told about %s\n", v.value.integer.value[1],
         event.data.elem.id.name);
  unsigned int tlv[6] = {ids[1].numid, 16};
  CHECK(ioctl(fd, SNDRV_CTL_IOCTL_TLV_READ, tlv) == 0);
  printf("decibels %d %u\n", (int)tlv[4], tlv[5]);
  close(fd);
}

static void play(void) {
  int fd = open_pcm("/dev/snd/pcmC0D0p", SNDRV_PCM_ACCESS_RW_INTERLEAVED);
  start_at(fd, PERIOD);
  static int16_t tone[9600 * 2];
  for (int k = 0; k < 9600 * 2; k++)
    tone[k] = 4096;
  // Twice the buffer: the call waits for room.
  struct snd_xferi x = {.buf = tone, .frames = 9600};
  CHECK(ioctl(fd, SNDRV_PCM_IOCTL_WRITEI_FRAMES, &x) == 0);
  CHECK(x.result == 9600);
  CHECK(ioctl(fd, SNDRV_PCM_IOCTL_DRAIN) == 0);
  printf("played %ld, state %d\n", (long)x.result, state_of(fd));

  // What runs out is an underrun.
  CHECK(ioctl(fd, SNDRV_PCM_IOCTL_PREPARE) == 0);
  CHECK(write(fd, tone, PERIOD * 4) == PERIOD * 4);
  usleep(100000);
  x.frames = PERIOD;
  int r = ioctl(fd, SNDRV_PCM_IOCTL_WRITEI_FRAMES, &x);
  printf("underrun %d %d\n", r < 0 && errno == EPIPE, state_of(fd));

  // A descriptor that does not wait says there is no room.
  CHECK(ioctl(fd, SNDRV_PCM_IOCTL_PREPARE) == 0);
  start_at(fd, BUFFER * 2);
  CHECK(fcntl(fd, F_SETFL, O_NONBLOCK) == 0);
  CHECK(write(fd, tone, BUFFER * 4) == BUFFER * 4);
  r = write(fd, tone, PERIOD * 4);
  printf("full %d\n", r < 0 && errno == EAGAIN);
  CHECK(ioctl(fd, SNDRV_PCM_IOCTL_DROP) == 0);
  close(fd);
}

static void play_mapped(void) {
  int fd =
      open_pcm("/dev/snd/pcmC0D0p", SNDRV_PCM_ACCESS_MMAP_INTERLEAVED);
  start_at(fd, BUFFER * 2);
  int16_t *ring =
      mmap(0, BUFFER * 4, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
  CHECK(ring != MAP_FAILED);
  volatile struct snd_pcm_mmap_status *status = mmap(
      0, 4096, PROT_READ, MAP_SHARED, fd, SNDRV_PCM_MMAP_OFFSET_STATUS);
  volatile struct snd_pcm_mmap_control *control =
      mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, fd,
           SNDRV_PCM_MMAP_OFFSET_CONTROL);
  CHECK(status != MAP_FAILED && control != MAP_FAILED);
  CHECK(status->state == SNDRV_PCM_STATE_PREPARED);
  for (int k = 0; k < BUFFER * 2; k++)
    ring[k] = 8192;
  // The program's pointer moves in the control page, and the hardware's in the status page,
  // without a system call.
  control->appl_ptr = 2400;
  CHECK(ioctl(fd, SNDRV_PCM_IOCTL_START) == 0);
  struct pollfd p = {fd, POLLOUT, 0};
  CHECK(poll(&p, 1, 2000) == 1 && (p.revents & POLLOUT));
  for (int k = 0; k < 200 && status->hw_ptr < 2400; k++)
    usleep(5000);
  printf("mapped %lu\n", (unsigned long)status->hw_ptr);
  CHECK(ioctl(fd, SNDRV_PCM_IOCTL_DROP) == 0);
  munmap(ring, BUFFER * 4);
  munmap((void *)status, 4096);
  munmap((void *)control, 4096);
  close(fd);
}

static void record(void) {
  int fd = open_pcm("/dev/snd/pcmC0D0c", SNDRV_PCM_ACCESS_RW_INTERLEAVED);
  static int16_t heard[4800 * 2];
  struct snd_xferi x = {.buf = heard, .frames = 4800};
  CHECK(ioctl(fd, SNDRV_PCM_IOCTL_READI_FRAMES, &x) == 0);
  int same = 1;
  for (int k = 0; k < 4800 * 2; k++)
    same &= heard[k] == 4096;
  printf("recorded %ld %d\n", (long)x.result, same);
  close(fd);
}

static void one_opener(void) {
  int fd = open_pcm("/dev/snd/pcmC0D0p", SNDRV_PCM_ACCESS_RW_INTERLEAVED);
  int busy = open("/dev/snd/pcmC0D0p", O_RDWR | O_NONBLOCK) < 0 &&
             errno == EBUSY;
  // What `dmix` does: the same stream, not another.
  int joined = open("/dev/snd/pcmC0D0p", O_RDWR | O_APPEND);
  CHECK(joined >= 0);
  int shared = state_of(joined) == SNDRV_PCM_STATE_PREPARED;
  int none = open("/dev/snd/pcmC0D0c", O_RDWR | O_APPEND) < 0 &&
             errno == EBADFD;
  close(joined);
  close(fd);
  // Free again.
  fd = open("/dev/snd/pcmC0D0p", O_RDWR | O_NONBLOCK);
  printf("opener %d %d %d %d\n", busy, shared, none, fd >= 0);
  close(fd);
}

static void linked(void) {
  int out = open_pcm("/dev/snd/pcmC0D0p", SNDRV_PCM_ACCESS_RW_INTERLEAVED);
  int in = open_pcm("/dev/snd/pcmC0D0c", SNDRV_PCM_ACCESS_RW_INTERLEAVED);
  start_at(out, BUFFER * 2);
  CHECK(ioctl(out, SNDRV_PCM_IOCTL_LINK, in) == 0);
  static int16_t tone[4800 * 2];
  for (int k = 0; k < 4800 * 2; k++)
    tone[k] = 2048;
  CHECK(write(out, tone, 4800 * 4) == 4800 * 4);
  CHECK(ioctl(out, SNDRV_PCM_IOCTL_START) == 0);
  int both = state_of(in) == SNDRV_PCM_STATE_RUNNING;
  // Rewinding takes back what was not heard yet, even what Windows already had.
  snd_pcm_uframes_t back = 3000;
  CHECK(ioctl(out, SNDRV_PCM_IOCTL_REWIND, &back) == 0);
  CHECK(ioctl(out, SNDRV_PCM_IOCTL_DROP) == 0);
  int dropped = state_of(in) == SNDRV_PCM_STATE_SETUP;
  CHECK(ioctl(out, SNDRV_PCM_IOCTL_UNLINK) == 0);
  int alone = ioctl(out, SNDRV_PCM_IOCTL_UNLINK) < 0 && errno == EALREADY;
  printf("linked %d %d %d, rewound %lu\n", both, dropped, alone,
         (unsigned long)back);
  close(out);
  close(in);
}

static void send_fd(int socket, int fd) {
  char byte = 0, space[CMSG_SPACE(sizeof fd)] = {0};
  struct iovec iov = {&byte, 1};
  struct msghdr m = {.msg_iov = &iov,
                     .msg_iovlen = 1,
                     .msg_control = space,
                     .msg_controllen = sizeof space};
  struct cmsghdr *c = CMSG_FIRSTHDR(&m);
  c->cmsg_level = SOL_SOCKET;
  c->cmsg_type = SCM_RIGHTS;
  c->cmsg_len = CMSG_LEN(sizeof fd);
  memcpy(CMSG_DATA(c), &fd, sizeof fd);
  CHECK(sendmsg(socket, &m, 0) == 1);
}

static int receive_fd(int socket) {
  char byte, space[CMSG_SPACE(sizeof(int))];
  struct iovec iov = {&byte, 1};
  struct msghdr m = {.msg_iov = &iov,
                     .msg_iovlen = 1,
                     .msg_control = space,
                     .msg_controllen = sizeof space};
  CHECK(recvmsg(socket, &m, 0) == 1);
  int fd;
  memcpy(&fd, CMSG_DATA(CMSG_FIRSTHDR(&m)), sizeof fd);
  return fd;
}

static void passed(void) {
  int pair[2];
  CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, pair) == 0);
  pid_t child = fork();
  CHECK(child >= 0);
  if (child == 0) {
    // Opened after the fork: only the socket brings it here.
    int fd = receive_fd(pair[1]);
    static int16_t silence[PERIOD * 2];
    int ok = state_of(fd) == SNDRV_PCM_STATE_PREPARED &&
             write(fd, silence, sizeof silence) == sizeof silence;
    _exit(ok ? 0 : 1);
  }
  int fd = open_pcm("/dev/snd/pcmC0D0p", SNDRV_PCM_ACCESS_RW_INTERLEAVED);
  start_at(fd, BUFFER * 2);
  send_fd(pair[0], fd);
  int status;
  CHECK(waitpid(child, &status, 0) == child);
  struct snd_pcm_status s;
  CHECK(ioctl(fd, SNDRV_PCM_IOCTL_STATUS, &s) == 0);
  printf("passed %d %lu\n", WIFEXITED(status) && WEXITSTATUS(status) == 0,
         (unsigned long)s.appl_ptr);
  close(fd);
  close(pair[0]);
  close(pair[1]);
}

static void timer(void) {
  int fd = open_pcm("/dev/snd/pcmC0D0p", SNDRV_PCM_ACCESS_RW_INTERLEAVED);
  int t = open("/dev/snd/timer", O_RDONLY);
  CHECK(t >= 0);
  struct snd_timer_select select = {
      .id = {.dev_class = SNDRV_TIMER_CLASS_PCM, .subdevice = 0}};
  CHECK(ioctl(t, SNDRV_TIMER_IOCTL_SELECT, &select) == 0);
  struct snd_timer_params params = {.flags = SNDRV_TIMER_PSFLG_AUTO,
                                    .ticks = 2};
  CHECK(ioctl(t, SNDRV_TIMER_IOCTL_PARAMS, &params) == 0);
  CHECK(ioctl(t, SNDRV_TIMER_IOCTL_START) == 0);
  static int16_t silence[BUFFER * 2];
  CHECK(write(fd, silence, sizeof silence) == sizeof silence);
  struct pollfd p = {t, POLLIN, 0};
  CHECK(poll(&p, 1, 2000) == 1);
  struct snd_timer_read tick;
  CHECK(read(t, &tick, sizeof tick) == sizeof tick);
  printf("timer %u %d\n", tick.resolution, tick.ticks >= 2);
  close(t);
  CHECK(ioctl(fd, SNDRV_PCM_IOCTL_DROP) == 0);
  close(fd);
}

static void files(void) {
  struct stat st;
  CHECK(stat("/dev/snd/pcmC0D0p", &st) == 0);
  printf("node %u:%u %d %o %u:%u\n", major(st.st_rdev), minor(st.st_rdev),
         S_ISCHR(st.st_mode), st.st_mode & 07777, st.st_uid, st.st_gid);
  char text[32] = {0};
  int fd = open("/sys/class/sound/pcmC0D0c/dev", O_RDONLY);
  CHECK(fd >= 0 && read(fd, text, sizeof text - 1) > 0);
  printf("sysfs %s", text);
  // Docker hides it from a container that is not privileged.
  printf("proc %d\n", open("/proc/asound/cards", O_RDONLY) < 0);
}

// Between containers that share the folder `dir`: the one with the card opens a device and
// sends it (`alsa give DIR`) to the one without it (`alsa take DIR`), which plays on it.
static void meet(const char *role, const char *dir) {
  struct sockaddr_un a = {.sun_family = AF_UNIX};
  snprintf(a.sun_path, sizeof a.sun_path, "%s/card", dir);
  int s = socket(AF_UNIX, SOCK_STREAM, 0);
  CHECK(s >= 0);
  static int16_t tone[PERIOD * 2];
  for (int k = 0; k < PERIOD * 2; k++)
    tone[k] = 8192;
  if (!strcmp(role, "take")) {
    CHECK(bind(s, (struct sockaddr *)&a, sizeof a) == 0 && listen(s, 1) == 0);
    int peer = accept(s, 0, 0);
    CHECK(peer >= 0);
    int fd = receive_fd(peer);
    int prepared = state_of(fd) == SNDRV_PCM_STATE_PREPARED;
    int wrote = write(fd, tone, sizeof tone) == sizeof tone;
    int drained = ioctl(fd, SNDRV_PCM_IOCTL_DRAIN) == 0;
    printf("took %d %d %d\n", prepared, wrote, drained);
    close(fd);
    CHECK(write(peer, "k", 1) == 1);
    return;
  }
  for (int i = 0; connect(s, (struct sockaddr *)&a, sizeof a); i++) {
    CHECK(i < 1000);
    usleep(10000);
  }
  int fd = open_pcm("/dev/snd/pcmC0D0p", SNDRV_PCM_ACCESS_RW_INTERLEAVED);
  start_at(fd, 1);
  send_fd(s, fd);
  char byte;
  CHECK(read(s, &byte, 1) == 1);
  struct snd_pcm_status status;
  CHECK(ioctl(fd, SNDRV_PCM_IOCTL_STATUS, &status) == 0);
  printf("gave %lu\n", (unsigned long)status.appl_ptr);
  close(fd);
}

int main(int argc, char **argv) {
  alarm(30);
  setvbuf(stdout, 0, _IOLBF, 0);
  if (argc == 3) {
    meet(argv[1], argv[2]);
    return 0;
  }
  files();
  mixer();
  play();
  play_mapped();
  record();
  one_opener();
  linked();
  passed();
  timer();
  puts("done");
  return 0;
}
