// Shared helpers for the macOS (MACN-cheese) and iOS (IPADN+) builds.
// Both are download-only: nothing is installed. The Mac copies finished
// files to a user-picked folder (default ~/Desktop). IPADN+ saves them
// into the app's Documents folder, which appears in the Files app.
import Foundation
import UIKit

enum MacPort {
    #if IPADN_PLUS
    static let appName = "IPADN+"
    static let isMac = false
    static let isIPADNPlus = true
    #elseif targetEnvironment(macCatalyst)
    static let appName = "MACN-cheese"
    static let isMac = true
    static let isIPADNPlus = false
    #else
    static let appName = "iPadn"
    static let isMac = false
    static let isIPADNPlus = false
    #endif

    /// MACN-cheese and IPADN+ never install apps (no itms-services / OTA / native install).
    static let isDownloadOnly = isMac || isIPADNPlus

    static var noInstallMessage: String {
        if isIPADNPlus {
            return "IPADN+ doesn't install apps. The file was saved to Files."
        }
        if isMac {
            return "MACN-cheese doesn't install apps. The file was saved to your Desktop instead."
        }
        return "This build doesn't install apps."
    }

    private static let folderKey = "macnExportFolder"
    private static let autoSaveKey = "macnAutoSave"

    static var defaultFolder: URL {
        if isIPADNPlus {
            return FileManager.default.urls(for: .documentDirectory, in: .userDomainMask).first
                ?? URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent("Documents", isDirectory: true)
        }
        // Finished .ipa / .apk files go straight to the Desktop by default on the Mac.
        return FileManager.default.urls(for: .desktopDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent("Desktop", isDirectory: true)
    }

    static var exportFolder: URL {
        get {
            if isIPADNPlus { return defaultFolder }
            if let path = UserDefaults.standard.string(forKey: folderKey), !path.isEmpty {
                return URL(fileURLWithPath: path, isDirectory: true)
            }
            return defaultFolder
        }
        set { UserDefaults.standard.set(newValue.path, forKey: folderKey) }
    }

    /// Copy finished downloads to the save folder automatically (on by default).
    static var autoSave: Bool {
        get { UserDefaults.standard.object(forKey: autoSaveKey) as? Bool ?? true }
        set { UserDefaults.standard.set(newValue, forKey: autoSaveKey) }
    }

    /// Copies `file` into the save folder as `name` (keeping the extension),
    /// never overwriting another file. Returns the saved copy.
    @discardableResult
    static func save(_ file: URL, as name: String? = nil) throws -> URL {
        let fm = FileManager.default
        let folder = exportFolder
        try fm.createDirectory(at: folder, withIntermediateDirectories: true)
        let ext = file.pathExtension
        let base = (name?.isEmpty == false ? name! : file.deletingPathExtension().lastPathComponent)
        var target = folder.appendingPathComponent(base).appendingPathExtension(ext)
        if fm.fileExists(atPath: target.path), sameSize(target, file) { return target }
        var n = 2
        while fm.fileExists(atPath: target.path) {
            target = folder.appendingPathComponent("\(base) (\(n))").appendingPathExtension(ext); n += 1
        }
        try fm.copyItem(at: file, to: target)   // APFS clone: instant, no extra space
        return target
    }

    private static func sameSize(_ a: URL, _ b: URL) -> Bool {
        let fm = FileManager.default
        guard let x = try? fm.attributesOfItem(atPath: a.path)[.size] as? NSNumber,
              let y = try? fm.attributesOfItem(atPath: b.path)[.size] as? NSNumber else { return false }
        return x == y
    }

    /// Finder window with the file selected on the Mac; on IPADN+ this
    /// opens the Files / share sheet for the saved copy.
    static func reveal(_ url: URL) {
        if isMac {
            if let cls = NSClassFromString("NSWorkspace") as? NSObject.Type,
               let ws = cls.value(forKey: "sharedWorkspace") as? NSObject {
                let sel = NSSelectorFromString("activateFileViewerSelectingURLs:")
                if ws.responds(to: sel) { ws.perform(sel, with: [url]); return }
            }
        }
        UIApplication.shared.open(url.deletingLastPathComponent())
    }

    static func openFolder() {
        try? FileManager.default.createDirectory(at: exportFolder, withIntermediateDirectories: true)
        UIApplication.shared.open(exportFolder)
    }

    /// Saves a finished download and shows it in Finder (Mac) or Files (iOS).
    @MainActor
    static func saveAndReveal(_ job: DownloadJob, manager: DownloadManager) throws {
        guard let file = manager.fileURL(job) else { return }
        let named = manager.exportURL(job) ?? file
        reveal(try save(file, as: named.deletingPathExtension().lastPathComponent))
    }

    @MainActor
    static func autoSaveFinished(_ job: DownloadJob, manager: DownloadManager) {
        guard isDownloadOnly, autoSave, let file = manager.fileURL(job) else { return }
        let named = manager.exportURL(job) ?? file
        _ = try? save(file, as: named.deletingPathExtension().lastPathComponent)
    }
}
