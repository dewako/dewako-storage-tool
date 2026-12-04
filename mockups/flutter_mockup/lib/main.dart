// UI mockup only. All values are sample data; no drive is read.
import 'dart:math';
import 'package:flutter/material.dart';

void main() => runApp(const App());

const good = Color(0xFF0CA30C), warn = Color(0xFFFAB219), crit = Color(0xFFD03B3B);

class Drive {
  const Drive(this.name, this.kind, this.health, this.perf, this.temp, this.days,
      this.written, this.life, this.bad, this.slow);
  final String name, kind, written, life;
  final int health, perf, temp, days, bad, slow;
}

const drives = [
  Drive('Samsung SSD 860 PRO', 'SSD · SATA · 256 GB', 98, 100, 34, 412, '21.4 TB', '> 1000 days', 0, 2),
  Drive('WDC WD20SPZX', 'HDD · SATA · 2 TB', 87, 94, 39, 655, '9.8 TB', '> 600 days', 0, 14),
  Drive('Example NVMe', 'NVMe · 1 TB', 95, 100, 47, 120, '18.2 TB', '> 900 days', 0, 1),
  Drive('Example failing HDD', 'HDD · USB · 1 TB', 31, 62, 52, 1904, '44.0 TB', '< 30 days', 23, 60),
];

(Color, String) state(int h) =>
    h >= 90 ? (good, '✓ Good') : h >= 60 ? (warn, '! Warning') : (crit, '✕ Critical');

class App extends StatefulWidget {
  const App({super.key});
  @override
  State<App> createState() => _AppState();
}

class _AppState extends State<App> {
  bool dark = true;
  int drive = 0;

  ThemeData theme() {
    final b = dark ? Brightness.dark : Brightness.light;
    final series = Color(dark ? 0xFF3987E5 : 0xFF2A78D6);
    return ThemeData(
      brightness: b,
      fontFamily: 'Segoe UI',
      colorScheme: ColorScheme.fromSeed(seedColor: series, brightness: b).copyWith(
          primary: series, surface: Color(dark ? 0xFF1A1A19 : 0xFFFCFCFB)),
      scaffoldBackgroundColor: Color(dark ? 0xFF0D0D0D : 0xFFF1F1EE),
    );
  }

  @override
  Widget build(BuildContext context) => MaterialApp(
        title: 'Dewako Storage Tool — Flutter mockup',
        debugShowCheckedModeBanner: false,
        theme: theme(),
        home: DefaultTabController(
          length: 4,
          child: Scaffold(
            body: Row(children: [
              SizedBox(width: 250, child: sidebar()),
              Expanded(
                child: Column(children: [
                  const Padding(
                      padding: EdgeInsets.all(12),
                      child: Text('Sample data. Nothing is read from your drives.')),
                  const TabBar(tabs: [
                    Tab(text: 'Overview'),
                    Tab(text: 'S.M.A.R.T.'),
                    Tab(text: 'Surface map'),
                    Tab(text: 'Tools'),
                  ]),
                  Expanded(
                    child: TabBarView(children: [
                      overview(drives[drive]),
                      smart(drives[drive]),
                      surfaceMap(drives[drive]),
                      tools(),
                    ]),
                  ),
                ]),
              ),
            ]),
          ),
        ),
      );

  Widget sidebar() => Material(
        child: Column(children: [
          const ListTile(
              title: Text('Dewako Storage Tool', style: TextStyle(fontWeight: FontWeight.w600)),
              subtitle: Text('Mockup B · Flutter')),
          Expanded(
            child: ListView(children: [
              for (final (i, d) in drives.indexed)
                ListTile(
                  selected: i == drive,
                  selectedTileColor: Colors.blue.withValues(alpha: .12),
                  title: Text(d.name),
                  subtitle: Text('${d.kind}\n${state(d.health).$2} · ${d.health}% · ${d.temp} °C'),
                  onTap: () => setState(() => drive = i),
                ),
            ]),
          ),
          SwitchListTile(
              title: const Text('Dark mode'),
              value: dark,
              onChanged: (v) => setState(() => dark = v)),
        ]),
      );

  Widget panel(String title, Widget child) => Card(
        child: Padding(
          padding: const EdgeInsets.all(14),
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text(title, style: const TextStyle(fontWeight: FontWeight.w600)),
            const SizedBox(height: 10),
            child,
          ]),
        ),
      );

  Widget tile(String label, String value, [double? fraction, Color? color]) => SizedBox(
        width: 190,
        height: 112,
        child: panel(
          label,
          Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text(value, style: const TextStyle(fontSize: 24, fontWeight: FontWeight.w600)),
            if (fraction != null)
              LinearProgressIndicator(value: fraction, color: color, minHeight: 6),
          ]),
        ),
      );

  Widget overview(Drive d) {
    final (color, label) = state(d.health);
    final message = d.health >= 90
        ? 'No problems found. No action needed.'
        : d.health >= 60
            ? 'Some wear signs. Keep backups current.'
            : 'Bad sectors detected. Back up now and replace the drive.';
    final health = [
      for (var i = 0; i < 30; i++)
        (d.health + (d.health < 60 ? (29 - i) * 1.4 : i < 15 ? 1 : 0)).roundToDouble()
    ];
    final temps = [for (var i = 0; i < 30; i++) (d.temp + sin(i / 2.3) * 3).roundToDouble()];
    return ListView(padding: const EdgeInsets.all(16), children: [
      panel(
          '${d.name} — ${d.kind}',
          Text.rich(TextSpan(children: [
            TextSpan(text: label, style: TextStyle(color: color, fontWeight: FontWeight.bold)),
            TextSpan(text: ' — $message'),
          ]))),
      Wrap(spacing: 4, runSpacing: 4, children: [
        tile('Health', '${d.health}%', d.health / 100, color),
        tile('Performance', '${d.perf}%', d.perf / 100, state(d.perf).$1),
        tile('Temperature', '${d.temp} °C', d.temp / 70,
            d.temp < 45 ? good : d.temp < 50 ? warn : crit),
        tile('Power-on time', '${d.days} days'),
        tile('Total written', d.written),
        tile('Estimated life', d.life),
      ]),
      panel('Health, last 30 days (%)', LineChart(health, 0, 100, '%')),
      panel('Temperature, last 30 days (°C)', LineChart(temps, 20, 70, ' °C')),
    ]);
  }

  Widget smart(Drive d) {
    final rows = [
      ('05', 'Reallocated sectors', d.bad, d.bad > 0),
      ('09', 'Power-on hours', d.days * 24, false),
      ('C2', 'Temperature', d.temp, false),
      ('C5', 'Pending sectors', d.bad > 0 ? 8 : 0, d.bad > 0),
      ('C6', 'Uncorrectable sectors', d.bad > 0 ? 3 : 0, d.bad > 0),
      ('C7', 'Interface CRC errors', 0, false),
    ];
    return SingleChildScrollView(
      padding: const EdgeInsets.all(16),
      child: panel(
        'S.M.A.R.T. attributes',
        SizedBox(
          width: double.infinity,
          child: DataTable(columns: const [
            DataColumn(label: Text('ID')),
            DataColumn(label: Text('Attribute')),
            DataColumn(label: Text('Raw value')),
            DataColumn(label: Text('Status')),
          ], rows: [
            for (final r in rows)
              DataRow(cells: [
                DataCell(Text(r.$1)),
                DataCell(Text(r.$2)),
                DataCell(Text('${r.$3}')),
                DataCell(Text(r.$4 ? '✕ Critical' : '✓ OK')),
              ]),
          ]),
        ),
      ),
    );
  }

  Widget surfaceMap(Drive d) {
    final cells = List.filled(1000, good);
    for (var i = 0; i < d.slow; i++) {
      cells[(i * 137 + 41) % 1000] = warn;
    }
    for (var i = 0; i < d.bad; i++) {
      cells[600 + (i * 7) % 90] = crit;
    }
    return ListView(padding: const EdgeInsets.all(16), children: [
      panel(
        'Surface map (read-only scan)',
        Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          GridView.count(
            crossAxisCount: 50,
            mainAxisSpacing: 2,
            crossAxisSpacing: 2,
            shrinkWrap: true,
            physics: const NeverScrollableScrollPhysics(),
            children: [
              for (final (i, c) in cells.indexed)
                Tooltip(
                  message: 'Block ${i + 1}: ${c == good ? 'good' : c == warn ? 'slow' : 'bad'}',
                  child: ColoredBox(color: c),
                ),
            ],
          ),
          const SizedBox(height: 10),
          Wrap(spacing: 16, children: [
            for (final (c, t) in [(good, '✓ Good'), (warn, '! Slow'), (crit, '✕ Bad')])
              Row(mainAxisSize: MainAxisSize.min, children: [
                Container(width: 10, height: 10, color: c),
                const SizedBox(width: 6),
                Text(t),
              ]),
            Text('${cells.where((c) => c == warn).length} slow, ${d.bad} bad of 1000 blocks'),
          ]),
        ]),
      ),
    ]);
  }

  Widget tools() => ListView(padding: const EdgeInsets.all(16), children: [
        Wrap(spacing: 4, runSpacing: 4, children: [
          for (final t in [
            'Short self-test', 'Extended self-test', 'Surface scan', 'Speed test', 'Seek test',
            'Backup', 'Alerts', 'Reports', 'Power management', 'Settings'
          ])
            SizedBox(width: 190, height: 100, child: panel(t, const Text('Planned feature'))),
        ]),
      ]);
}

/// Single-series line chart with a hover readout.
class LineChart extends StatefulWidget {
  const LineChart(this.values, this.min, this.max, this.unit, {super.key});
  final List<double> values;
  final double min, max;
  final String unit;
  @override
  State<LineChart> createState() => _LineChartState();
}

class _LineChartState extends State<LineChart> {
  int? hover;

  @override
  Widget build(BuildContext context) => LayoutBuilder(builder: (context, box) {
        final scheme = Theme.of(context).colorScheme;
        final last = widget.values.length - 1;
        return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Text(hover == null
              ? 'Day 1 to Day ${last + 1}'
              : 'Day ${hover! + 1}: ${widget.values[hover!].round()}${widget.unit}'),
          MouseRegion(
            onHover: (e) => setState(() => hover =
                ((e.localPosition.dx - 34) / (box.maxWidth - 34) * last).round().clamp(0, last)),
            onExit: (_) => setState(() => hover = null),
            child: CustomPaint(
              size: Size(box.maxWidth, 150),
              painter: LinePainter(widget.values, widget.min, widget.max, hover, scheme.primary,
                  scheme.onSurface.withValues(alpha: .55)),
            ),
          ),
        ]);
      });
}

class LinePainter extends CustomPainter {
  LinePainter(this.values, this.min, this.max, this.hover, this.series, this.muted);
  final List<double> values;
  final double min, max;
  final int? hover;
  final Color series, muted;

  @override
  void paint(Canvas canvas, Size size) {
    double x(int i) => 34 + i * (size.width - 34) / (values.length - 1);
    double y(double v) => 8 + (max - v) * (size.height - 16) / (max - min);
    for (final g in [min, (min + max) / 2, max]) {
      canvas.drawLine(
          Offset(34, y(g)), Offset(size.width, y(g)), Paint()..color = muted.withValues(alpha: .2));
      final label = TextPainter(
          text: TextSpan(text: '${g.round()}', style: TextStyle(color: muted, fontSize: 11)),
          textDirection: TextDirection.ltr)
        ..layout();
      label.paint(canvas, Offset(0, y(g) - 7));
    }
    final path = Path()..moveTo(x(0), y(values[0]));
    for (var i = 1; i < values.length; i++) {
      path.lineTo(x(i), y(values[i]));
    }
    canvas.drawPath(
        path,
        Paint()
          ..color = series
          ..strokeWidth = 2
          ..style = PaintingStyle.stroke);
    if (hover != null) {
      canvas.drawCircle(Offset(x(hover!), y(values[hover!])), 4, Paint()..color = series);
    }
  }

  @override
  bool shouldRepaint(LinePainter old) => true;
}
