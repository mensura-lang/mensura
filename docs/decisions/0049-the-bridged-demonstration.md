# 0049: The bridged demonstration

## Status

Accepted (2026-11-29).  The third slice of `ROADMAP.md` M7, and the last
of the minimal functional demonstration.  Runs a program beside an industrial
IoT platform with `serve` (ADR 0045) and `deploy` (ADR 0046) as they
shipped.  One language change, decision 4, which widens what `dense`
(ADR 0038) accepts as a population; everything else is a program, a
configuration, and a test.  Restates the roadmap's demonstration
criterion where the toolchain cannot meet it as written (decision 6).

**Implemented** (2026-11-29): decision 4 in the checker and the runtime,
with the amendment to ADR 0038 and its corpus cases; the stand-in and its
deploy configuration of decision 2; and the end-to-end test of decision 9,
`crates/mensura-serve/tests/press_monitoring.rs`.  What the
implementation found, none of it changing a decision:

- **The runtime needed one change after all.**  Decision 4 says the
  runtime pairs the population's columns by position, which is true of
  the grid it enumerates.  It is not true of the watermark grain: `dense`
  found each grain column in the population by name, and the grain is
  named as the registry names it (`sensor.plant`).  The grain columns are
  now found in the windowed rows' residual key and read at the same
  position of the population's, which is the same renaming.
- **The match is structural, like the one it extends.**  The table type
  carries no nominal unit, so "a field whose unit is the population's
  unit" is checked as "the residual key is `f.c` for each of the
  population's key columns `c`, in order and in the same domain".  A
  reference to another unit with an identical key would match, exactly
  as a directly keyed population of another unit with the same key
  columns already does.  A reference with a different key, or a
  reference beside a further key column, is rejected.
- **The replay runs three hours of history.**  With a one-hour bound, a
  quarter hour of a sensor that stopped reporting closes only once the
  replay's floor (its cursor minus the bound) is an hour and a quarter
  past it, so a shorter replay cannot show the stopped sensor appearing
  in `silent_windows`.
- **The workload found a quadratic cost.**  A bag lambda (a scan's
  mapper and order key, a `fold`'s mapper) copied the whole evaluation
  scope once per element, and the scope holds the bag itself, so
  `heating_rate` over an hour of one sensor's readings took seconds.  The
  scope is now copied once per lambda and the parameter rebound per
  element; the three-hour replay materializes in well under a second.
- **The test drives the router in process.**  The ten-times-rate run
  against the compose bundle under its memory limit stays a manual step
  before the shared host is touched, with the test's generator; it is
  not a CI test.

## Context

Slices 7.1 and 7.2 give a program a service and a bundle.  Neither has
yet met a workload that was not written to fit it.  The platform this
slice runs beside is a telemetry pipeline whose operational copy is
deliberately permissive: it validates in warning mode, stores a missing
field as null, ignores extras, and stamps arrival time beside the
device's own.  That is the right policy for a copy whose job is to lose
nothing.  It also means nothing downstream can say which rows are whole,
which unit a column is in, or whether a window of readings is final,
and those are the facts Mensura's types carry.

The roadmap fixes the shape: a thin bridge on the platform's side
subscribes to one topic family, maps each payload to a name-keyed
record, and posts JSON Lines batches to the intake.  No Mensura
transport work.  The workload is an industrial press: each press
carries a variable number of temperature sensors, each reading carries
the controller's set point beside the measured value, and a sensor that
cannot produce a number reports a flag instead (over range) or nothing.
One reading per sensor per second.

What remained to decide is everything between "the bridge posts
records" and "the criterion is met": what the program declares, which
of the platform's oddities become rejections and which become typed
facts, who advances the closure floor when the data is a replay, and
how much of this the Mensura repository carries given that the real
program names the platform's devices and stays with the platform.

Drafting the program against the current toolchain surfaced two gaps.
`dense` cannot complete a grid whose entity key is a unit reference,
because it compares the population's key to the windowed rows' key by
column name, and a reference flattens to dotted columns (ADR 0032).
And the intake cannot reject a value sent in the wrong unit, because a
dimensioned column ingests a bare base-unit magnitude and a Celsius
temperature is a plausible kelvin one.

## Decision

1. **The demonstration is a program, a deploy configuration, a bridge,
   and a replay.  Only the first two are Mensura's.**  The bridge and
   the replay read the platform's payloads and exports, so they live
   with the platform, and so does the real program, since it names the
   platform's devices.  The toolchain gains nothing platform-specific.

2. **The repository carries a stand-in.**
   `docs/examples/press-monitoring.mensura` declares the same tables
   and views over generic names, and the examples gate checks it on
   every pull request, so a toolchain change that would break the
   demonstration fails CI here rather than at the plant.  Beside it,
   `docs/examples/press-monitoring.deploy.toml` is the compose
   configuration of the first host: one instance, all three roles,
   embedded SQLite, a memory limit, and the principals of decision 7.

3. **The data model.**

   ```mensura
   unit Sensor {
     plant:  string
     serial: string
     sensor: int
   }

   store sensors {
     unit { Sensor }
     attr {
       label:     string
       activated: instant
     }
   }

   unit Reading {
     sensor:   Sensor
     taken_at: instant
   }

   registry readings {
     unit { Reading }
     domain { sensor: sensors }
     attr {
       temperature: temperature[real]
       setpoint:    temperature[real]?
     }
     lateness { taken_at: 1.0 * si.hour }
   }

   enum Fault {
     "over_range"
     "no_value"
   }

   registry faults {
     unit { Reading }
     domain { sensor: sensors }
     attr { fault: Fault }
     lateness { taken_at: 1.0 * si.hour }
   }
   ```

   - **One row per sensor per reading.**  The sensor count varies per
     press, so a column per sensor would make the schema a function of
     the fleet.  The key is the sensor and the moment the device took
     the reading, so the watermark grain (ADR 0041) is the sensor.
   - **The population is a store, loaded once.**  `sensors` is the
     population `dense` completes the grid over, with `activated` as
     its lower bound.  It is loaded by hand from the platform's device
     inventory, not fed by the bridge.
   - **The reference is enforced.**  `domain { sensor: sensors }` makes
     a reading from a sensor the inventory does not list a violated
     reference, rejected at the intake (409).  A press that was
     commissioned but never entered into the inventory is a real
     defect in the platform's data, and it surfaces here.
   - **A flag is a fault, not a missing temperature.**  An over-range
     flag or a null value is recorded in `faults`, keyed identically,
     and never as an optional `temperature`.  A fold demands a total
     column (ADR 0039), so an optional temperature would
     cost every peak a `??` whose default is false about the domain,
     and the sensor did report something: it reported a state.
   - **Event time is required.**  A record without the device's own
     time is dropped by the bridge with a log line.  Arrival time is
     not substituted: windows over arrival time are windows over the
     network, and "late" would mean late at the bridge.
   - **The set point is optional** because not every controller
     reports one, and nothing folds it.

4. **`dense` accepts a population reached through a reference.**  When
   the windowed rows' key, without the window column, is exactly the
   flattening of one unit-reference field `f` whose unit is the
   population's unit, the population matches: `f.plant`, `f.serial`,
   `f.sensor` line up with `plant`, `serial`, `sensor` in declaration
   order.  ADR 0032 defines the dotted columns as the referenced
   unit's key, so the match is a renaming and the completed grid is
   the same rectangle.  The runtime already pairs the columns by
   position and needs no change.  Every other key mismatch is still
   rejected with today's diagnostic.  Without this, decision 3 must
   choose between the reference (decision 3's intake rejection) and
   the dense grid (the silent-window view); the stand-in keeps both.

5. **The views.**

   ```mensura
   view peaks {
     readings |> window w taken_at (1.0 * si.minute) (1.0 * si.minute)
              |> demote taken_at
              |> closed
              |> map_bags |k, b| (.peak = bag.max b.temperature, .n = #b)
   }

   view sensor_health {
     readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute)
              |> demote taken_at
              |> closed
              |> map_bags |k, b| (.n = #b.temperature,
                                  .peak = bag.max b.temperature)
              |> dense w sensors activated
   }

   view silent_windows {
     sensor_health |> flat_map |_, r| if r.n == 0 then (.n = r.n) else ()
   }

   view heating_rate {
     readings
       |> demote taken_at
       |> map_bags |k, b| (
            .at       = b.taken_at,
            .temp     = b.temperature,
            .previous = series.lag (|r| r.temperature) (|r| r.taken_at) b,
            .prev_at  = series.lag (|r| r.taken_at) (|r| r.taken_at) b
          )
       |> flat_map |_, r| (
            .at   = r.at,
            .rate = (r.temp - r.previous) / (r.at - r.prev_at)
          )
   }
   ```

   None carries an `assume`.  `peaks` and `sensor_health` are final
   rows by `closed` (ADR 0037); `silent_windows` lists the windows in
   which a sensor produced no temperature, including sensors that
   never reported, and only grows on rerun; `heating_rate` is
   honestly absent on each sensor's first reading.  The views are the
   ones the platform cannot compute honestly today, which is the
   point of running beside it.

6. **Units are converted by the bridge, and the criterion says so.**
   The bridge converts every dimensioned value to its base unit
   (kelvin for temperatures) before posting, as
   `docs/toolkit/05-ingestion.md` requires.  The intake therefore
   cannot reject a unit mistake: 180.0 sent for 180 degrees Celsius
   decodes as 180 K.  The roadmap's first criterion lists "a unit"
   among the intake's rejections, and it is restated: the intake
   rejects a value that does not decode (a string where a number is
   declared, an integer for a `real`), and a wrong unit is caught only
   once the payload contract declares an input unit per column
   (ADR 0026 decision 7), which belongs with the topic-to-table
   mapping of slice 7.4.

7. **The closure floor follows the data's clock, never the host's.**
   The floor is advanced by a caller on the platform's side under its
   own principal, scoped `floor:readings` and `floor:faults`, and
   nowhere else (ADR 0046's open question, answered for this
   deployment and not in the toolchain).
   - **Live**, the caller advances each floor to the host's time minus
     the bound minus a margin.  Here the host's clock is a fair proxy
     for event time, and the margin absorbs the skew between them.
   - **Replayed**, the replay posts history in event-time order and
     advances each floor to its own cursor minus the bound.  A floor
     taken from the host's clock would sit years ahead of replayed
     data and refuse every batch.
   The bridge holds a write-only principal (`write:readings`,
   `write:faults`), and readers a read-only one, so no single token
   can both write rows and declare windows final.

8. **The bound starts generous, and stays until migrations land.**  A
   `lateness` contract is part of the schema fingerprint, so changing
   it is refused by the schema guard until typed migrations exist.
   The program starts at one hour, longer than any outage buffer the
   platform documents, and tightening it from the rejection log is
   work for the migration slice, not for this one.

9. **The criterion is a test, over a seeded generator.**  An
   end-to-end test in `crates/mensura-serve/tests/` runs the stand-in
   program over rows from a deterministic generator in the test code.
   The generator models a few presses with a varying number of
   sensors, one reading per sensor per second, temperatures following
   the set point with noise, warm-up ramps, and set point changes, and
   injects each defect the criterion names, every one paired with the
   status the intake must answer:
   - an outage whose buffered readings arrive within the bound
     (accepted), and one that arrives past it (409, late);
   - a re-sent reading with a different value (409, conflict);
   - a reading from a sensor missing from `sensors` (409, violated
     reference);
   - an integer sent for a `real` (422);
   - over-range and null bursts, which land in `faults` (accepted);
   - a sensor that stops reporting, which must appear in
     `silent_windows`.

   Run at ten times the real rate against the compose bundle under
   its memory limit, the same generator measures throughput and
   memory before the shared host is touched.  It needs no toolchain
   feature, since its output is JSON Lines, and it stays in the tests
   until a manual rehearsal wants it as a command.  It is not the
   rehearsal: a simulator finds only the defects it was given, and
   criterion 1 asks for defects in the platform's own data, which is
   what the replay of decision 7 supplies.

   The test asserts each item of the criterion:
   1. a late row, a conflicting duplicate, a reading from a sensor
      missing from `sensors`, and a value that does not decode are each
      rejected with the status and message the bridge will log, and a
      re-sent identical batch is a no-op (ADR 0045 decision 11);
   2. `silent_windows` is identical across re-reads and across a rerun
      over the same log, and a sensor that stops reporting appears in
      it once the floor passes its windows, rather than vanishing;
   3. a program differing in a view body redeploys over the same
      database with no migration, and one differing in `readings` is
      refused by the schema guard with a diagnostic naming the table.
   The live run on the platform's development stack is then a
   rehearsal of a tested contract, and what it adds is the rejection
   log of real data.

10. **Visualization stays outside the toolchain.**  `mensura serve`
    gains no user interface.  The demonstration reads its views with a
    dashboard tool over `GET /<view>` and a read-only principal (a
    JSON data source in a stock dashboard, running in the developer's
    compose stack, not on the shared host), or with a page on the
    platform's own frontend that calls Mensura from its server so the
    token never reaches a browser.  A UI in `serve` would put a bearer
    token in the browser, which ADR 0045 does not cover, and the end
    user's own surface is the agent projection of slice 7.6.

## Consequences

- The demonstration exercises 7.1 and 7.2 unchanged, apart from
  decision 4, and the stand-in guards it in CI.
- The rejection log is the deliverable on the platform's side: each
  entry names a record and a field, and decision 3 sorts the
  platform's oddities into rejections (unknown sensor, late, duplicate
  with different values, undecodable) and typed facts (faults, an
  absent set point).
- A sensor that only reports faults appears in `silent_windows`, which
  is correct for the question "when was there no temperature" and
  wrong for "when was the sensor offline".  The second question reads
  `faults` too, and is left to the first consumer who asks it.
- At one row per sensor per second, the first host's disk lasts about
  a year without retention.  The deployment can start; it cannot run
  unattended past that.

## Alternatives considered

1. **A column per sensor.**  Rejected: the sensor count varies per
   press, and a schema that changes with the fleet is a migration per
   commissioning.
2. **An optional temperature with a status column.**  Rejected by
   decision 3: every fold would need a `??`, and the honest defaults
   do not exist.
3. **Flat key columns instead of the reference.**  Type-checks today
   with no language change, at the price of the intake's unknown-sensor
   rejection, which is the most useful rejection the platform's data
   will produce.  Decision 4 is smaller than the loss.
4. **The floor from the host's clock, in the toolchain.**  Rejected for
   the reasons ADR 0041 and ADR 0046 give, and decision 7 adds a
   third: it is wrong for every replay.
5. **Arrival time as a fallback for event time.**  Rejected by decision
   3: it changes what every window means and the program cannot tell
   which rows used it.

## Open questions

- **Retention.**  Dropping rows below the closure floor, with its
  interaction with the write log (ADR 0045) and with `dense`, whose
  grid starts at `activated` and would report dropped history as
  silence.  The next ADR, needed before the deployment runs for a
  year.
- **The input unit per column.**  Decision 6's restated criterion
  waits on it; it lands with the payload contract of slice 7.4.
- **Reads at scale.**  `GET /<view>` answers the whole table, and
  `peaks` grows by 1440 rows per sensor per day, so a polling dashboard
  slows every day.  Filtering by key range and paging are ADR 0045's
  open question; decision 10's dashboard is its first consumer, and
  the design belongs before the dashboard watches more than a day.
- **Offline versus silent.**  Whether a view that reads both
  registries belongs in the stand-in, or waits for a consumer.

## Forward references

- `docs/examples/press-monitoring.mensura` and
  `docs/examples/press-monitoring.deploy.toml`, decision 2.
- An amendment to ADR 0038 for decision 4, written when this ADR is
  accepted, with corpus accept and reject cases.
- The end-to-end test and generator of decision 9.
- A reads-at-scale design (filtering and paging, ADR 0045), wanted by
  decision 10's dashboard.
- The retention ADR, and typed schema migrations (which decision 8
  waits on).
