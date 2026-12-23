# simmixer-engine

Native low-latency audio engine for SimMixer. It reads the existing
`%USERPROFILE%\simmixer.json` (never writes it) and mixes the four VB-Cable
channels to the headset:

- WASAPI event-driven, headset in exclusive mode at its minimum period
  (falls back to the low-latency shared stream)
- a watchdog on that stream: if the headset starts asking for sound too slowly
  (the robot-voice fault), it tops the queue up, restarts the stream or
  reopens the device, and says so in the log
- per-channel lock-free ring, adaptive cushion and windowed-sinc resampler
  (drift and jitter without stretch/skip clicks)
- the same 10-band EQ, knob curve and gains as SimMixer, look-ahead limiter
- knob board on the COM port from the json
- battery level of a Logitech G733, read through its USB receiver once a
  minute (every 10 s on the cable) on a background thread (off unless the json has `"battery": true`)
- stats every 30 s in `%USERPROFILE%\simmixer_engine.log`

Run it with SimMixer closed. `--tap` enables the test hook used by the
benchmark scripts.

GitHub Actions builds `simmixer-engine.exe` on every push; tagging `vX.Y.Z`
publishes a release.

The settings window shows `%USERPROFILE%\SimMixer\background.jpg` (or `.png`)
behind its panels if there is one. The picture is not part of this repository.
