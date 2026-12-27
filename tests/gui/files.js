// Stands in for GNOME Files: writes down what it was asked to select.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const [log] = ARGV;
const service = Gio.DBusExportedObject.wrapJSObject(`<node><interface name="org.freedesktop.FileManager1">
    <method name="ShowItems"><arg type="as" direction="in"/><arg type="s" direction="in"/></method>
</interface></node>`, {
    ShowItems(uris) {
        const stream = Gio.File.new_for_path(log).append_to(Gio.FileCreateFlags.NONE, null);
        stream.write_all(uris.map(uri => `${Gio.File.new_for_uri(uri).get_path()}\n`).join(''), null);
        stream.close(null);
    },
});
service.export(Gio.DBus.session, '/org/freedesktop/FileManager1');
Gio.bus_own_name(Gio.BusType.SESSION, 'org.freedesktop.FileManager1', Gio.BusNameOwnerFlags.NONE, null, null, null);
new GLib.MainLoop(null, false).run();
